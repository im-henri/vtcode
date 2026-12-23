pub(crate) mod containers;
mod controls;
pub(crate) mod menu;
mod navigation;
mod preview;
use controls::{Control, Header, RowTarget};
use navigation::{Navigation, Trail};

pub(crate) fn decode(value: serde_json::Value) -> Vec<Row> {
    let serde_json::Value::Array(items) = value else {
        return Vec::new();
    };
    items
        .into_iter()
        .take(4096)
        .filter_map(|item| {
            let mut row: Row = serde_json::from_value(item).ok()?;
            row.depth = row.depth.min(12);
            row.source_line = row
                .source_line
                .filter(|s| s.len() <= 1024 && !s.chars().any(|c| c.is_control() && c != '\t'));
            row.open_view = row.open_view.filter(|id| {
                !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
            });
            row.branch = row
                .branch
                .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control));
            row.navigation = row.navigation.filter(Navigation::valid);
            row.actions.truncate(8);
            row.actions.retain(menu::RowAction::valid);
            (row.label.len() <= 1024
                && row.detail.len() <= 2048
                && row.kind.len() <= 32
                && !row
                    .label
                    .chars()
                    .chain(row.detail.chars())
                    .any(char::is_control))
            .then_some(row)
        })
        .collect()
}

#[derive(Debug, serde::Deserialize, Clone, PartialEq)]
pub(crate) struct Row {
    pub label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub collapsed: bool,
    pub meter: Option<u8>,
    navigation: Option<Navigation>,
    branch: Option<String>,
    #[serde(default)]
    depth: u8,
    pub location: Option<lsp_types::Location>,
    #[serde(rename = "sourceLine", default)]
    pub source_line: Option<String>,
    #[serde(rename = "openView", default)]
    open_view: Option<String>,
    pub command: Option<String>,
    #[serde(default)]
    pub actions: Vec<menu::RowAction>,
}

use crate::app::{ActivePane, App, SidebarView, TabKind};
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use serde_json::json;
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, PartialEq, Eq)]
struct View {
    owner: String,
    id: String,
    title: String,
    provider: String,
    group: String,
    description: String,
    source_first: bool,
    source_browser: bool,
    file_lists: bool,
    share_trail: bool,
    language: Option<String>,
    inspect: bool,
}

#[derive(Default)]
pub(crate) struct State {
    previous_view: Option<usize>,
    workspace_files: bool,
    reveal_current: bool,
    menu: menu::Menu,
    scope: Option<std::sync::Arc<crate::lsp::wasm::ScopeInfo>>,
    trail: Trail,
    views: Vec<View>,
    groups: Vec<controls::Group>,
    filtering: bool,
    current: usize,
    document: Option<(u64, u64)>,
    cursor: Option<(usize, usize)>,
    requests: [Option<i64>; 2],
    outline: Vec<Row>,
    inspect: Vec<Row>,
    published: String,
    status: String,
    filter: String,
    pinned: bool,
    folded: HashSet<String>,
    saved: std::collections::HashMap<usize, (String, HashSet<String>)>,
    matches: usize,
    first_match: Option<usize>,
    before_filter: Option<(usize, usize)>,
    keyboard_at: Option<(u16, u16)>,
    visible: Vec<usize>,
    selected: usize,
    scroll: usize,
    height: usize,
}

impl State {
    pub(crate) fn invalidate(&mut self) {
        self.workspace_files = false;
        self.reveal_current = false;
        self.scope = None;
        self.pinned = false;
        self.filtering = false;
        self.before_filter = None;
        self.trail = Trail::default();
        self.document = None;
        self.cursor = None;
        self.requests = [None; 2];
        self.outline.clear();
        self.inspect.clear();
        self.visible.clear();
        self.published.clear();
        self.status.clear();
        self.scroll = 0;
        self.selected = 0;
    }

    fn row(&self, index: usize) -> &Row {
        if index < self.inspect.len() {
            &self.inspect[index]
        } else {
            &self.outline[index - self.inspect.len()]
        }
    }

    fn is_folded(&self, row: &Row) -> bool {
        self.filter.is_empty() && (row.collapsed ^ self.folded.contains(&row.label))
    }

    fn toggle_pin(&mut self) {
        if self.file_browser() {
            return;
        }
        if self.document.is_some() && self.requests == [None; 2] && !self.trail.pending {
            self.pinned = !self.pinned;
            if !self.pinned && self.trail.depth() > 0 {
                // A pinned graph can have a different focus even if the
                // editor cursor never left the root.
                self.cursor = None;
            }
        }
    }

    fn toggle_section(&mut self, name: String) {
        if self.filter.is_empty() {
            if !self.folded.remove(&name) {
                self.folded.insert(name);
            }
            self.rebuild();
        }
    }

    fn clear_filter(&mut self) {
        self.filtering = false;
        self.filter.clear();
        if let Some((selected, scroll)) = self.before_filter.take() {
            self.selected = selected;
            self.scroll = scroll;
        }
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.visible.clear();
        self.matches = 0;
        self.first_match = None;
        let needle = self.filter.to_lowercase();
        let terms: Vec<_> = needle.split_whitespace().collect();
        let mut group = String::new();
        let grouped = self.grouped();
        let mut hidden = false;
        let mut heading = None;
        let mut parents = Vec::with_capacity(6);
        for (index, row) in self.inspect.iter().chain(&self.outline).enumerate() {
            if index == self.inspect.len() {
                hidden = false;
                heading = None;
                group.clear();
                parents.clear();
            }
            parents.truncate(usize::from(row.depth));
            if row.kind == "section" {
                hidden = self.is_folded(row);
                if needle.is_empty() {
                    self.visible.push(index);
                } else {
                    heading = Some(index);
                    group = row.label.to_lowercase();
                }
            } else if !hidden
                && (needle.is_empty() || {
                    let name = row.label.to_lowercase();
                    let detail = row.detail.to_lowercase();
                    if grouped {
                        terms.iter().all(|term| {
                            name.contains(term) || detail.contains(term) || group.contains(term)
                        })
                    } else {
                        name.contains(&needle) || detail.contains(&needle)
                    }
                })
            {
                self.matches += 1;
                if let Some(i) = heading.take() {
                    self.visible.push(i);
                }
                for &parent in &parents {
                    if self.visible.last().is_none_or(|&prev| prev < parent) {
                        self.visible.push(parent);
                    }
                }
                if !needle.is_empty() {
                    self.first_match.get_or_insert(self.visible.len());
                }
                self.visible.push(index);
            }
            if !needle.is_empty() && row.branch.is_some() {
                parents.push(index);
            }
        }
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
        self.skip_info(false);
        self.scroll_by(0);
    }

    fn skip_info(&mut self, back: bool) {
        if !self.grouped() {
            return;
        }
        let active = |&pos: &usize| self.row_target(self.visible[pos], 0, None) != RowTarget::Info;
        let before = || (0..=self.selected).rev().find(active);
        let after = || (self.selected..self.visible.len()).find(active);
        if !self.visible.is_empty()
            && let Some(pos) = if back {
                before().or_else(after)
            } else {
                after().or_else(before)
            }
        {
            self.selected = pos;
        }
    }

    pub(crate) fn scroll_by(&mut self, delta: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(self.visible.len().saturating_sub(self.height.max(1)));
    }

    fn reveal(&mut self) {
        self.scroll = self
            .scroll
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(self.height.max(1)));
    }

    fn next_view(&mut self, back: bool) {
        let n = self.views.len();
        if n < 2 {
            return;
        }
        self.select_view((self.current + if back { n - 1 } else { 1 }) % n);
    }

    fn select_view(&mut self, current: usize) {
        self.switch_view(current, false);
    }

    fn switch_view(&mut self, current: usize, shortcut: bool) {
        if current == self.current {
            return;
        }
        self.before_filter = None;
        let previous = self.current;
        let old = &self.views[previous];
        let next = &self.views[current];
        if next.source_browser && !old.source_browser && old.owner == next.owner {
            self.previous_view = Some(previous);
        }
        let linked = (shortcut
            || (old.share_trail
                && next.share_trail
                && !old.group.is_empty()
                && old.group == next.group))
            && old.inspect
            && next.inspect
            && old.owner == next.owner
            && old.language == next.language
            && old.language.is_some()
            && self.trail.anchor.is_some();
        self.saved.insert(
            self.current,
            (
                std::mem::take(&mut self.filter),
                std::mem::take(&mut self.folded),
            ),
        );
        if !next.source_browser
            && let Some(group) = self.groups.iter_mut().find(|g| g.views.contains(&current))
        {
            group.last = current;
        }
        self.current = current;
        (self.filter, self.folded) = self.saved.remove(&current).unwrap_or_default();
        if !linked {
            self.invalidate();
            return;
        }
        if shortcut {
            // A direct link is for this exact cursor target, even if pinned.
            // Avoid hiding its uses behind a search from an earlier visit.
            self.filter.clear();
            let anchor = self.trail.anchor.take();
            self.trail = Trail::default();
            self.trail.anchor = anchor;
        }
        // Keep only the route and viewport. Regenerate rows against the current
        // index, even if a source jump has pinned the original editor position.
        self.trail.switch_view(
            previous,
            current,
            self.selected,
            self.scroll,
            &self.views[current].id,
        );
        self.selected = 0;
        self.scroll = 0;
        self.requests = [None; 2];
        self.inspect.clear();
        self.outline.clear();
        self.visible.clear();
        self.filtering = false;
        self.status = "Loading…".into();
    }

    fn message(&mut self, message: &str) -> bool {
        if self.status == message && self.document.is_none() {
            return false;
        }
        self.invalidate();
        self.status = message.into();
        true
    }
}

impl App {
    fn active_source_matches(&self, index: usize) -> bool {
        let Some(language) = self
            .custom_sidebar
            .views
            .get(index)
            .and_then(|v| v.language.as_deref())
        else {
            return false;
        };
        self.tabs
            .get(self.active_tab)
            .filter(|tab| tab.kind == TabKind::File)
            .and_then(|tab| tab.editor.file_path.as_deref())
            .filter(|path| {
                self.remote_workspace.is_none() || crate::remote::workspace::is_view_key(path)
            })
            .is_some_and(|path| {
                self.lsp_manager
                    .configs
                    .iter()
                    .any(|c| c.language == language && c.handles_file(path))
            })
    }

    pub(crate) fn poll_custom_sidebar(&mut self) -> bool {
        if self.sidebar_view != SidebarView::Custom
            || !self.sidebar_is_visible()
            || self.sidebar_in_zen()
        {
            return false;
        }
        let matches = self.active_source_matches(self.custom_sidebar.current);
        let state = &mut self.custom_sidebar;
        let Some(view) = state.views.get(state.current) else {
            return false;
        };
        let Some(language) = &view.language else {
            state.scope = None;
            let Some(content) = self
                .extension_manager
                .records
                .iter()
                .find(|r| r.manifest.id == view.owner)
                .and_then(|r| r.views.get(&view.id))
                .map(|view| &view.content)
                .filter(|text| text.len() <= 256 * 1024)
            else {
                return state.message("No content yet");
            };
            if state.published == *content {
                return false;
            }
            state.published.clone_from(content);
            state.outline = decode(serde_json::from_str(content).unwrap_or_default());
            state.status.clear();
            state.rebuild();
            return true;
        };
        let manager = &mut self.lsp_manager;
        if !manager
            .wasm_servers
            .get(language)
            .is_some_and(|p| p.extension_id == view.owner)
        {
            return state.message("Language provider inactive");
        }
        if let Some(error) = manager.startup_errors.get(language) {
            return state.message(error);
        }
        let navigating = state.trail.pending;
        if navigating {
            state.trail.pending = false;
            if let Some((idx, mut params)) = state.trail.anchor.clone()
                && let Some(client) = manager
                    .clients
                    .get_mut(idx)
                    .filter(|c| c.language == *language)
            {
                if std::mem::take(&mut state.trail.view_changed) {
                    state.requests[0] = client
                        .send_request("vtcode/sidebar", Some(params.clone()))
                        .ok();
                }
                params["trail"] = state.trail.tokens();
                params["expanded"] = json!(state.trail.expanded);
                state.requests[1] = client.send_request("vtcode/inspect", Some(params)).ok();
            }
            if state.requests[1].is_none() {
                return state.message("Navigation unavailable");
            }
        }
        if state.pinned {
            return navigating | state.receive(&mut manager.sidebar_replies, false);
        }
        if !matches && state.file_browser() {
            // Listing a design does not require opening a buffer. An absent
            // textDocument tells the provider there is no editor to highlight.
            let Some(idx) = manager
                .clients
                .iter()
                .position(|c| c.language == *language && !c.server_dead)
            else {
                return state.message(if manager.workspace_root.is_absolute() {
                    "Choose a folder for all its sources, or a file list for a specific design."
                } else {
                    "Choose a folder to open it as a workspace. A file list opens its containing folder."
                });
            };
            let Some(scope) = manager
                .wasm_scopes
                .get(language)
                .filter(|_| manager.clients[idx].initialized)
            else {
                return state.message("Indexing sources…");
            };
            let changed = !state.workspace_files;
            let newer = state
                .scope
                .as_ref()
                .is_none_or(|old| !std::sync::Arc::ptr_eq(old, scope));
            state.scope = Some(scope.clone());
            if changed {
                state.document = None;
                state.cursor = None;
                state.workspace_files = true;
                state.requests = [None; 2];
                state.outline.clear();
                state.inspect.clear();
                state.visible.clear();
                state.scroll = 0;
                state.selected = 0;
                state.folded.clear();
                state.status = "Loading files…".into();
            }
            if changed || newer {
                let params = json!({"view":view.id,"sourceBrowser":true});
                let client = &mut manager.clients[idx];
                state.requests[0] = client
                    .send_request("vtcode/sidebar", Some(params.clone()))
                    .ok();
                if view.inspect {
                    state.trail = Trail::anchor(idx, &params);
                    state.requests[1] = client.send_request("vtcode/inspect", Some(params)).ok();
                }
            }
            return changed | state.receive(&mut manager.sidebar_replies, false);
        }
        if state.workspace_files {
            state.workspace_files = false;
            state.trail = Trail::default();
        }
        if !matches && state.files_index().is_some() {
            let scope = manager.wasm_scopes.get(language).cloned();
            let changed = state.message("Open a source from Files to use this view.");
            state.scope = scope;
            return changed;
        }
        let Some(editor) = self
            .tabs
            .get(self.active_tab)
            .filter(|tab| tab.kind == TabKind::File)
            .map(|tab| &tab.editor)
            .filter(|ed| !ed.bg_loading && !ed.large_file_mode)
        else {
            return state.message("Open a matching source file");
        };
        let Some(path) = editor.file_path.as_deref().filter(|path| {
            manager
                .configs
                .iter()
                .any(|c| c.language == *language && c.handles_file(path))
        }) else {
            return state.message("Open a matching source file");
        };
        let Some(idx) = manager
            .document_feedback_client(path)
            .filter(|&i| manager.clients[i].language == *language)
            .filter(|_| manager.last_notified_version.get(path) == Some(&editor.content_version))
        else {
            return state.message("Indexing workspace…");
        };
        let doc = (editor.navigation_id, editor.content_version);
        let scope = manager
            .wasm_scopes
            .get(language)
            .filter(|info| info.file.as_deref() == Some(path));
        let scope_changed = match (&state.scope, scope) {
            (Some(old), Some(new)) => !std::sync::Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        if scope_changed {
            state.scope = scope.cloned();
        }
        let cursor = (editor.cursor_line, editor.cursor_col);
        let changed = state.document != Some(doc);
        let mut redraw = navigating || scope_changed;
        if changed || (view.inspect && state.cursor != Some(cursor)) {
            let Ok(uri) = lsp_types::Url::from_file_path(path) else {
                return false;
            };
            let mut params = json!({"view":view.id, "textDocument":{"uri":uri},
                "position":{"line": cursor.0,"character":crate::lsp_positions::to_utf16(&editor.rope,cursor.0,cursor.1)}});
            if view.source_browser {
                params["sourceBrowser"] = json!(true);
            }
            let client = &mut manager.clients[idx];
            if changed {
                if state.document.is_none_or(|(id, _)| id != doc.0) {
                    if view.source_browser {
                        // File groups can default to open for the current file.
                        // Do not carry fold inversions across document changes.
                        state.folded.clear();
                        state.reveal_current = true;
                    }
                    state.scroll = 0;
                    state.selected = 0;
                    state.outline.clear();
                    state.inspect.clear();
                    state.visible.clear();
                }
                state.requests[0] = client
                    .send_request("vtcode/sidebar", Some(params.clone()))
                    .ok();
                state.document = state.requests[0].map(|_| doc);
                state.status = if view.source_browser {
                    "Loading files…"
                } else {
                    "Loading outline…"
                }
                .into();
                redraw = true;
            }
            if view.inspect && (!view.source_browser || changed) {
                state.trail = Trail::anchor(idx, &params);
                state.requests[1] = client.send_request("vtcode/inspect", Some(params)).ok();
                state.cursor = state.requests[1].map(|_| cursor);
            }
            if view.source_browser {
                state.cursor = Some(cursor);
            }
        }
        redraw |= state.receive(
            &mut manager.sidebar_replies,
            self.active_pane == ActivePane::Editor,
        );
        redraw
    }
}

fn activate(app: &mut App, pointer: Option<(usize, usize)>, follow: bool) {
    let state = &mut app.custom_sidebar;
    let Some(&idx) = state.visible.get(state.selected) else {
        return;
    };
    let (width, x) = pointer.map_or((0, None), |(w, x)| (w, Some(x)));
    let target = if follow && state.can_navigate(idx) && state.row(idx).navigation.is_some() {
        RowTarget::Follow
    } else {
        state.row_target(idx, width, x)
    };
    let row = state.row(idx);
    match target {
        RowTarget::Toggle => state.toggle_section(row.label.clone()),
        RowTarget::Branch => state.toggle_branch(idx),
        RowTarget::Follow => state.navigate(row.navigation.clone().unwrap()),
        RowTarget::Source => {
            let loc = row.location.clone().unwrap();
            navigation::open_source(app, &loc);
        }
        RowTarget::View(next) => state.switch_view(next, true),
        RowTarget::Command => {
            let owner = state.views[state.current].owner.clone();
            let id = row.command.clone().unwrap();
            app.run_extension_command_with_optional_context(&owner, &id, None);
        }
        RowTarget::Info => {}
    }
}

pub(crate) fn jump(app: &mut App, loc: &lsp_types::Location) -> bool {
    let Ok(path) = loc.uri.to_file_path() else {
        return false;
    };
    let current = app
        .editor()
        .is_some_and(|ed| ed.file_path.as_ref() == Some(&path));
    if !current
        && ((app.remote_workspace.is_some()
            && !crate::remote::workspace::is_workspace_key(&app.explorer.root, &path))
            || !app.explorer.root.is_absolute()
            || !path.starts_with(&app.explorer.root))
    {
        return false;
    }
    app.push_nav_history();
    if !current {
        app.open_file(&path);
    }
    if let Some(ed) = app
        .editor_mut()
        .filter(|e| e.file_path.as_ref() == Some(&path))
    {
        ed.clear_selection();
        ed.set_lsp_cursor(loc.range.start.line as usize, loc.range.start.character);
        ed.center_cursor();
    }
    app.active_pane = ActivePane::Editor;
    app.finish_navigation();
    app.editor()
        .is_some_and(|ed| ed.file_path.as_ref() == Some(&path))
}

pub(crate) fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    let s = &mut app.custom_sidebar;
    // A stationary pointer must not override arrow-key or filter previews.
    s.keyboard_at = Some((app.mouse_col, app.mouse_row));
    match code {
        KeyCode::Char('s' | 'S') if modifiers.contains(KeyModifiers::ALT) && s.has_sources() => {
            if let Some(area) = app.explorer_area {
                let y = area.y + s.scope_row() as u16;
                menu::sources(app, area.x + 1, y);
            }
        }
        KeyCode::F(5) if s.file_browser() && s.scope.is_some() => menu::refresh(app),
        KeyCode::Tab | KeyCode::BackTab => {
            s.next_view(code == KeyCode::BackTab || modifiers.contains(KeyModifiers::SHIFT))
        }
        KeyCode::Esc if s.filter.is_empty() && !s.filtering => app.active_pane = ActivePane::Editor,
        KeyCode::Char(' ') if s.filter.is_empty() => s.toggle_pin(),
        KeyCode::Char('c' | 'C') if modifiers.contains(KeyModifiers::CONTROL) => {
            if let Some(&idx) = s.visible.get(s.selected) {
                let text = s.row(idx).label.clone();
                menu::copy(app, text);
            }
        }
        KeyCode::F(10) if modifiers.contains(KeyModifiers::SHIFT) => {
            if let Some(area) = app.explorer_area {
                s.reveal();
                let y = area.y + s.first_row() as u16 + (s.selected - s.scroll) as u16;
                menu::sidebar(app, area.x + 2, y);
            }
        }
        KeyCode::F(12) => {
            if let Some(loc) = s
                .visible
                .get(s.selected)
                .and_then(|&i| s.row(i).location.clone())
            {
                navigation::open_source(app, &loc);
            }
        }
        KeyCode::Home if modifiers.contains(KeyModifiers::CONTROL) && s.trail.depth() > 0 => {
            s.navigate(Navigation::Back(s.trail.depth()));
        }
        KeyCode::Backspace if s.filter.is_empty() && s.trail.depth() > 0 => {
            s.navigate(Navigation::Back(1))
        }
        KeyCode::Left | KeyCode::Right if s.branch_key(code == KeyCode::Right) => {}
        KeyCode::Left => {
            if let Some(&idx) = s.visible.get(s.selected) {
                let row = s.row(idx);
                if row.kind == "section" && !s.is_folded(row) {
                    s.toggle_section(row.label.clone());
                } else if let Some(i) = s.visible[..s.selected]
                    .iter()
                    .rposition(|&i| s.row(i).kind == "section")
                {
                    s.selected = i;
                    s.reveal();
                }
            }
        }
        KeyCode::Right
            if s.visible
                .get(s.selected)
                .is_some_and(|&i| s.row(i).kind == "section" && !s.is_folded(s.row(i))) =>
        {
            if s.visible
                .get(s.selected + 1)
                .is_some_and(|&i| s.row(i).kind != "section")
            {
                s.selected += 1;
                s.reveal();
            }
        }
        KeyCode::Enter | KeyCode::Right => {
            activate(app, None, modifiers.contains(KeyModifiers::SHIFT))
        }
        KeyCode::Down
        | KeyCode::Up
        | KeyCode::PageUp
        | KeyCode::PageDown
        | KeyCode::Home
        | KeyCode::End => {
            let page = s.height.max(1);
            s.selected = match code {
                KeyCode::Down => s.selected + 1,
                KeyCode::Up => s.selected.saturating_sub(1),
                KeyCode::PageUp => s.selected.saturating_sub(page),
                KeyCode::PageDown => s.selected + page,
                KeyCode::Home => 0,
                _ => usize::MAX,
            }
            .min(s.visible.len().saturating_sub(1));
            s.skip_info(matches!(code, KeyCode::Up | KeyCode::PageUp | KeyCode::End));
            s.reveal();
        }
        _ => {
            match code {
                KeyCode::Esc => {
                    s.clear_filter();
                    return;
                }
                KeyCode::Backspace => {
                    s.filter.pop();
                    if s.filter.is_empty() {
                        s.clear_filter();
                        return;
                    }
                }
                KeyCode::Char(c)
                    if (modifiers - KeyModifiers::SHIFT).is_empty()
                        && !c.is_control()
                        && s.filter.len() < 128 =>
                {
                    if s.filter.is_empty() {
                        s.before_filter = Some((s.selected, s.scroll));
                    }
                    s.filter.push(c)
                }
                _ => return,
            }
            s.rebuild();
            s.scroll = 0;
            s.selected = s.first_match.unwrap_or(0);
            s.skip_info(false);
            if s.height > 0 {
                s.reveal();
            }
        }
    }
}

// Use the same theme layers in both views. The tooltip composites them
// against the actual popup surface, including translucent hover backgrounds.
pub(crate) fn role(
    kind: &str,
    ui: &crate::theme_workbench::WorkbenchColors,
) -> (&'static str, crate::theme_workbench::ColorLayer) {
    let c = &ui.chart_colors;
    match kind {
        "context" => ("▤", ui.description_foreground),
        "focus" => ("◉", c[5]),
        "history" => ("↶", c[0]),
        "cycle" => ("↩", c[4]),
        "more" => ("⋯", c[0]),
        "control" => ("⊢", c[4]),
        "module" | "class" | "interface" | "package" => ("◇", c[3]),
        "instance" => ("↳", c[0]),
        "input" | "read" => ("→", c[1]),
        "output" | "write" => ("←", c[2]),
        "inout" | "connection" => ("↔", c[5]),
        "signal" | "variable" => ("∿", c[5]),
        "number" => ("#", c[2]),
        "register" => ("▣", c[3]),
        "clock" => ("◷", c[1]),
        "upstream" => ("↖", c[1]),
        "downstream" => ("↘", c[2]),
        "parameter" | "constant" | "macro" => ("#", c[3]),
        "function" | "task" => ("ƒ", c[2]),
        "file" => ("▤", c[1]),
        "success" => ("✓", c[0]),
        "warning" => ("!", ui.problem_icons[1]),
        "error" => ("×", ui.problem_icons[0]),
        "code" => ("│", c[5]),
        "symbol" => ("◆", c[3]),
        "info" => ("i", c[1]),
        "reference" => ("·", ui.description_foreground),
        _ => (" ", ui.sidebar_foreground),
    }
}

// Chart accents may be designed for fills. Preserve the role's hue by
// blending toward the theme's own text color on low-contrast surfaces.
fn legible(
    preferred: ratatui::style::Color,
    surface: ratatui::style::Color,
    text: ratatui::style::Color,
) -> ratatui::style::Color {
    for step in 0..8 {
        let c = crate::app_theme::lerp_color(preferred, text, step as f32 / 8.0);
        if crate::ui_colors::contrast_ratio(c, surface).is_none_or(|r| r >= 4.5) {
            return c;
        }
    }
    text
}

pub(crate) fn hover<'a>(
    rows: &'a [Row],
    colors: &crate::app_theme::ThemeColors,
    max_width: u16,
) -> crate::ui_widgets::Tooltip<'a> {
    // Reserve room for metadata (direction, width, etc.) before shortening
    // generated names. Leave space for the tooltip frame and role glyph.
    let available = usize::from(max_width.saturating_sub(6));
    let width = rows
        .iter()
        .map(|r| {
            r.label.width()
                + if r.detail.is_empty() {
                    0
                } else {
                    r.detail.width() + 4
                }
        })
        .max()
        .unwrap_or_default()
        .min(available);
    let lines = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let (mark, _) = role(&row.kind, &colors.ui);
            let style = if i == 0 {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let detail = clip(
                &row.detail,
                width.saturating_sub(7).min((width * 2 / 3).max(16)),
            );
            let reserved = if detail.is_empty() {
                0
            } else {
                detail.width() + 2
            };
            let label = symbol_label(&row.label, width.saturating_sub(reserved));
            let mut spans = vec![Span::styled(format!("{mark} {label}"), style)];
            if !detail.is_empty() {
                let gap = width.saturating_sub(label.width() + detail.width());
                spans.push(Span::styled(format!("{}{detail}", " ".repeat(gap)), style));
            }
            Line::from(spans)
        })
        .collect();
    let mut popup = crate::ui_widgets::Tooltip::hover(lines, colors).max_width(max_width);
    let style = colors.ui.hover_style(colors.bg_editor);
    let bg = style.bg.unwrap_or(colors.bg_editor);
    let fg = style.fg.unwrap_or(colors.fg_text);
    for (i, row) in rows.iter().enumerate() {
        let layer = role(&row.kind, &colors.ui).1;
        let preferred = layer.over(bg).unwrap_or(fg);
        if i == 0
            && let ratatui::style::Color::Rgb(r, g, b) = preferred
        {
            popup = popup.line_colors(
                i,
                crate::theme_workbench::ControlColors {
                    background: crate::theme_workbench::ColorLayer::rgba(r, g, b, 24),
                    ..Default::default()
                },
            );
        }
        let adjusted = legible(preferred, bg, fg);
        popup = popup.span_foreground(
            i,
            0,
            if preferred == adjusted {
                layer
            } else {
                crate::theme_workbench::ColorLayer::opaque(adjusted)
            },
        );
    }
    popup
}

// A tab always occupies the same columns for painting and hit testing.
// In a narrow sidebar, keep a moving window around the selected tab.
fn tabs(s: &State, width: usize) -> impl Iterator<Item = (usize, usize, usize)> {
    let count = s.views.len().min((width / 6).max(1));
    let first = s
        .current
        .saturating_sub(count / 2)
        .min(s.views.len() - count);
    // Give each caption its own column of breathing room when the names fit.
    let natural = |v: &View| v.title.rsplit(" · ").next().unwrap_or(&v.title).width() + 1;
    let required = s.views[first..first + count]
        .iter()
        .map(natural)
        .sum::<usize>();
    let mut left = 0;
    (0..count).map(move |i| {
        let start = left;
        let extra = width.saturating_sub(required);
        left += if required <= width {
            natural(&s.views[first + i]) + extra * (i + 1) / count - extra * i / count
        } else {
            width * (i + 1) / count - width * i / count
        };
        (first + i, start, left)
    })
}

pub(crate) fn click(app: &mut App, col: u16, row: u16) {
    let Some(area) = app.explorer_area else {
        return;
    };
    app.active_pane = ActivePane::Explorer;
    let s = &mut app.custom_sidebar;
    s.keyboard_at = None;
    let Some(x) = col
        .checked_sub(area.x + u16::from(app.sidebar_right))
        .map(usize::from)
    else {
        return;
    };
    let Some(y) = row.checked_sub(area.y).map(usize::from) else {
        return;
    };
    let width = area.width.saturating_sub(1) as usize;
    if x >= width || y >= area.height as usize {
        return;
    }
    let first = s.first_row();
    if y < first {
        match Header::new(s, width).at(x, y) {
            Some(Control::Back) => s.navigate(Navigation::Back(1)),
            Some(Control::Pin) => s.toggle_pin(),
            Some(Control::Sources) => menu::sources(app, col, row),
            Some(Control::Files(index)) => s.select_view(index),
            Some(Control::Refresh) => menu::refresh(app),
            Some(Control::PickFolder) => menu::pick_sources(app, false),
            Some(Control::PickList) => menu::pick_sources(app, true),
            Some(Control::View(i) | Control::Group(i)) => s.select_view(i),
            Some(Control::Filter) => s.filtering = true,
            Some(Control::Clear) => s.clear_filter(),
            None => {}
        }
    } else {
        let offset = y - first;
        if offset < s.height && s.scroll + offset < s.visible.len() {
            s.filtering = false;
            let position = s.scroll + offset;
            if s.row_target(s.visible[position], width, Some(x)) != RowTarget::Info {
                s.selected = position;
                activate(app, Some((width, x)), false);
            }
        }
    }
    app.poll_custom_sidebar();
}
fn clip(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.into();
    }
    if width == 0 {
        return String::new();
    }
    format!("{}…", crate::ui_pickers::truncate_to_width(text, width - 1))
}

fn source_name(path: &std::path::Path) -> std::borrow::Cow<'_, str> {
    crate::remote::workspace::display_name(path)
        .map(std::borrow::Cow::Owned)
        .unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy())
}

fn source_label<'a>(
    path: &'a std::path::Path,
    root: &std::path::Path,
) -> std::borrow::Cow<'a, str> {
    crate::remote::workspace::display_key(path)
        .map(std::borrow::Cow::Owned)
        .unwrap_or_else(|| path.strip_prefix(root).unwrap_or(path).to_string_lossy())
}

// Generated instances often differ only in a trailing number or hash.
fn symbol_label(text: &str, width: usize) -> String {
    if text.width() <= width || width < 9 || !text.is_ascii() {
        return clip(text, width);
    }
    let tail = (width / 3).min(8);
    format!(
        "{}…{}",
        &text[..width - tail - 1],
        &text[text.len() - tail..]
    )
}

// Keep a match in the middle of a long generated identifier visible.
fn filtered_label(text: &str, width: usize, needle: &str) -> String {
    if !needle.is_empty()
        && text.is_ascii()
        && text.len() > width
        && width >= 5
        && let Some(i) = text.to_ascii_lowercase().find(needle)
    {
        let start = i
            .saturating_sub(width.saturating_sub(needle.len() + 2) / 2)
            .min(text.len() - width + 1);
        if start > 0 {
            return format!("…{}", clip(&text[start..], width - 1));
        }
        return clip(text, width);
    }
    symbol_label(text, width)
}

fn matched(spans: &mut Vec<Span<'static>>, text: String, needle: &str, normal: Style, hit: Style) {
    if !needle.is_empty()
        && let Some(i) = text.to_ascii_lowercase().find(needle)
    {
        spans.push(Span::styled(text[..i].to_owned(), normal));
        spans.push(Span::styled(text[i..i + needle.len()].to_owned(), hit));
        spans.push(Span::styled(text[i + needle.len()..].to_owned(), normal));
    } else {
        spans.push(Span::styled(text, normal));
    }
}

pub(crate) fn draw(f: &mut Frame, app: &mut App, mut area: Rect) {
    area.width = area.width.saturating_sub(1);
    area.x += u16::from(app.sidebar_right);
    if area.is_empty() {
        return;
    }
    let bg = app.colors.bg_sidebar;
    let ui = &app.colors.ui;
    let fg = ui.sidebar_text_color(bg);
    let muted = Style::default().fg(ui.description_color(bg)).bg(bg);
    let style = Style::default().fg(fg).bg(bg);
    let bold = Modifier::BOLD;
    let focused = app.active_pane == ActivePane::Explorer;
    let w = area.width as usize;
    let first = app.custom_sidebar.first_row();
    let expanded_footer = area.height >= 14;
    f.render_widget(Block::default().style(style), area);
    Header::new(&app.custom_sidebar, w).draw(f, app, area);
    let rect = |n: usize| Rect::new(area.x, area.y + n as u16, area.width, 1);
    let accent = |idx, surface| ui.readable_foreground(ui.chart_color(idx, surface), surface, 4.5);
    let state = &mut app.custom_sidebar;
    let multi = state.views.len() > 1;
    let grouped = state.grouped();
    let preview_rows = preview::height(state, area);
    state.height = (area.height as usize)
        .saturating_sub(first + 1 + usize::from(expanded_footer) + preview_rows);
    state.scroll_by(0);
    if state.height == 0 {
        return;
    }
    if state.reveal_current && state.requests == [None; 2] {
        state.reveal_current = false;
        if state.filter.is_empty()
            && let Some(i) = state
                .visible
                .iter()
                .position(|&i| state.row(i).kind == "focus")
        {
            state.selected = i;
            state.reveal();
        }
    }
    if state.visible.is_empty() {
        let message = if !state.status.is_empty() {
            state.status.as_str()
        } else if state.filter.is_empty() && state.file_browser() {
            "No matching source files in this selection"
        } else if state.filter.is_empty() {
            "No symbols"
        } else {
            "No matches · Esc to clear"
        };
        f.render_widget(
            Paragraph::new(message)
                .wrap(ratatui::widgets::Wrap { trim: true })
                .style(muted),
            Rect::new(
                area.x + 1,
                area.y + first as u16,
                area.width - 1,
                state.height as u16,
            ),
        );
    }
    let needle = state.filter.to_ascii_lowercase();
    let term_for = |text: &str| {
        if grouped && needle.contains(' ') {
            let lower = text.to_ascii_lowercase();
            needle
                .split_whitespace()
                .filter(|term| lower.contains(term))
                .max_by_key(|s| s.len())
                .unwrap_or_default()
        } else {
            needle.as_str()
        }
    };
    let total = state.visible.len();
    let thumb = (state.height * state.height / total.max(1)).clamp(1, state.height);
    let top = state.scroll * (state.height - thumb) / total.saturating_sub(state.height).max(1);
    let (track, slider) = ui.scrollbar_colors(bg, false, false);
    let mut over_row = None;
    if state.keyboard_at != Some((app.mouse_col, app.mouse_row)) {
        state.keyboard_at = None;
    }
    for (n, &i) in state
        .visible
        .iter()
        .skip(state.scroll)
        .take(state.height)
        .enumerate()
    {
        let row = state.row(i);
        let selected = state.selected == state.scroll + n
            && focused
            && !(grouped && state.row_target(i, w, None) == RowTarget::Info);
        let target = rect(n + first);
        let mouse = (state.keyboard_at.is_none()
            && target.contains((app.mouse_col, app.mouse_row).into()))
        .then(|| (app.mouse_col - target.x) as usize);
        let action = state.row_target(i, w, mouse);
        if mouse.is_some() {
            over_row = Some((i, action));
        }
        let hovered = mouse.is_some() && action != RowTarget::Info;
        let section = row.kind == "section";
        let context = row.kind == "context";
        let main = row.kind == "focus";
        let files = state.file_browser();
        let base = if files && section {
            ui.list_row_style(ui.sidebar_foreground, bg, selected, focused, hovered)
                .add_modifier(bold)
        } else if main || section || context {
            ui.list_row_style(
                ui.section_foreground,
                ui.bg_section,
                selected,
                focused,
                hovered,
            )
            .add_modifier(bold)
        } else {
            ui.list_row_style(ui.sidebar_foreground, bg, selected, focused, hovered)
        };
        let surface = base.bg.unwrap_or(bg);
        let (mark, layer) = if section {
            let child =
                (i + 1 < state.inspect.len() + state.outline.len()).then(|| state.row(i + 1));
            (
                if !state.filter.is_empty() {
                    " "
                } else if state.is_folded(row) {
                    "▸"
                } else {
                    "▾"
                },
                child.map_or(ui.chart_colors[1], |c| role(&c.kind, ui).1),
            )
        } else if files && row.kind == "file" {
            (" ", ui.description_foreground)
        } else {
            role(&row.kind, ui)
        };
        let preferred = layer.over(surface).unwrap_or(fg);
        let color = legible(preferred, surface, base.fg.unwrap_or(fg));
        let mut label = if selected
            || row.kind.is_empty()
            || (grouped && !main && !matches!(row.kind.as_str(), "warning" | "error" | "success"))
        {
            base
        } else {
            base.fg(color)
        };
        if grouped && !selected && matches!(row.kind.as_str(), "info" | "reference" | "context") {
            label = base.fg(ui.description_color(surface)).remove_modifier(bold);
        }
        if grouped && hovered && action == RowTarget::Source {
            label = label.add_modifier(Modifier::UNDERLINED);
        }
        let small = if section && !grouped {
            ui.badge_style(surface)
        } else {
            base.fg(ui.description_color(surface))
        };
        let hit = base
            .fg(ui.list_match_color(surface, selected))
            .add_modifier(bold | Modifier::UNDERLINED);
        let mut branch = String::new();
        if !files
            && state.can_navigate(i)
            && w >= 18
            && (row.depth > 0
                || row.branch.is_some()
                || (row.navigation.is_some() && !matches!(row.kind.as_str(), "history" | "more")))
        {
            let below = &state.visible[state.scroll + n + 1..];
            let has_next = |depth: u8| {
                below
                    .iter()
                    .map(|&j| state.row(j))
                    .find(|r| r.depth <= depth)
                    .is_some_and(|r| r.depth == depth && r.kind != "section")
            };
            for depth in row.depth - controls::shown_depth(row, w)..row.depth {
                branch.push_str(if has_next(depth) { "│ " } else { "  " });
            }
            branch.push(if has_next(row.depth) { '├' } else { '└' });
            branch.push(match row.branch.as_deref() {
                Some(key) if state.trail.expanded.contains(key) => '▾',
                Some(_) => '▸',
                None => '─',
            });
            branch.push(' ');
        }
        if grouped
            && !section
            && (!main || files)
            && !context
            && branch.is_empty()
            && i >= state.inspect.len()
            && w >= 26
            && (!files || row.depth > 0)
        {
            branch.push_str("  ");
        }
        let link: std::borrow::Cow<'static, str> = if let RowTarget::View(next) = action {
            let caption = state.views[next].caption();
            if w >= caption.width() + row.label.width() + 8 {
                format!(" {caption} › ").into()
            } else {
                " › ".into()
            }
        } else {
            state.action_label(i, w).into()
        };
        let arrow = if (grouped || state.source_first())
            && row.location.is_some()
            && w >= 18
            && (!state.file_browser() || hovered)
        {
            " ↗"
        } else {
            ""
        };
        let budget = w.saturating_sub(4 + branch.width() + arrow.width() + link.width());
        let detail = if main
            && grouped
            && row.label.width() + row.detail.width() + 1 > budget
            && let Some((_, value)) = row.detail.rsplit_once(" · ")
            && value.width() <= budget / 2
        {
            // Prefer a complete measurement over a clipped qualifier.
            value.to_owned()
        } else if section && !grouped && !row.detail.is_empty() {
            format!(" {} ", row.detail)
        } else {
            row.detail.clone()
        };
        let room = if grouped && detail.width() + row.label.width() < budget {
            detail.width()
        } else if grouped && row.navigation.is_some() && detail.width() > 5 {
            // Generated instance names are secondary to the net and bit select.
            // Avoid leaving two fragments when hiding one would fit the other.
            let spare = budget.saturating_sub(row.label.width() + 1);
            if spare >= 8 {
                detail.width().min(spare)
            } else {
                0
            }
        } else {
            detail.width().min(if section || main || context {
                budget / 2
            } else if row.navigation.is_some() {
                budget * 2 / 5
            } else {
                budget / 3
            })
        };
        let spare = budget.saturating_sub(room + row.label.width() + 2);
        let meter = row
            .meter
            .filter(|_| budget >= 22 && needle.is_empty() && (!grouped || spare >= 4));
        let bar_width = if meter.is_some() {
            (budget / 3).min(12).min(if grouped { spare } else { 12 })
        } else {
            0
        };
        let meter_room = bar_width + usize::from(bar_width > 0);
        let name_term = term_for(&row.label);
        let detail_term = term_for(&detail);
        let name = filtered_label(
            &row.label,
            budget.saturating_sub(room + usize::from(room > 0) + meter_room),
            name_term,
        );
        let gap = budget.saturating_sub(room + name.width() + meter_room);
        let mut spans = vec![Span::styled(
            format!("{}{branch}{mark} ", if selected { "▏" } else { " " }),
            base.fg(color).add_modifier(bold),
        )];
        matched(&mut spans, name, name_term, label, hit);
        spans.push(Span::raw(" ".repeat(gap)));
        if let Some(percent) = meter {
            let filled = (usize::from(percent.min(100)) * bar_width).div_ceil(100);
            spans.push(Span::styled(
                "━".repeat(filled),
                base.fg(color).add_modifier(bold),
            ));
            spans.push(Span::styled(
                "─".repeat(bar_width - filled),
                small.add_modifier(Modifier::DIM),
            ));
            spans.push(Span::raw(" "));
        }
        matched(
            &mut spans,
            filtered_label(&detail, room, detail_term),
            detail_term,
            small,
            hit,
        );
        if !arrow.is_empty() {
            let arrow_style = if hovered && action == RowTarget::Source {
                base.fg(accent(1, surface)).add_modifier(bold)
            } else {
                small
            };
            spans.push(Span::styled(arrow, arrow_style));
        }
        if !link.is_empty() {
            let button = if hovered && matches!(action, RowTarget::Follow | RowTarget::View(_)) {
                ui.badge_style(surface)
            } else {
                let fill = crate::app_theme::lerp_color(surface, accent(1, surface), 0.12);
                base.bg(fill).fg(accent(1, fill))
            };
            spans.push(Span::styled(link, button.add_modifier(bold)));
        }
        f.render_widget(Paragraph::new(Line::from(spans)).style(base), target);
        if total > state.height {
            let fill = if (top..top + thumb).contains(&n) {
                slider
            } else {
                track
            };
            f.buffer_mut()[(area.right() - 1, target.y)].set_bg(fill);
        }
    }
    if grouped || state.source_first() {
        controls::footer(f, app, area, over_row);
        return;
    }
    let active = state
        .visible
        .get(state.selected)
        .filter(|_| focused)
        .map(|&i| state.row(i));
    if expanded_footer {
        let desc = if !state.status.is_empty() {
            state.status.clone()
        } else if let Some(row) = active.filter(|r| r.kind != "section") {
            format!("{}  {}", row.label, row.detail)
        } else if !state.filter.is_empty() {
            format!("{} matches", state.matches)
        } else if total > state.height {
            format!(
                "{}–{} of {}",
                state.scroll + 1,
                (state.scroll + state.height).min(total),
                total
            )
        } else if multi {
            "Tab · switch view".into()
        } else {
            "Type to filter".into()
        };
        f.render_widget(
            Paragraph::new(format!(" {}", symbol_label(&desc, w.saturating_sub(2))))
                .style(style.fg(accent(1, bg))),
            rect(area.height as usize - 2),
        );
    }
    let footer = if active.is_some_and(|r| r.branch.is_some()) {
        let open = active
            .and_then(|r| r.branch.as_ref())
            .is_some_and(|k| state.trail.expanded.contains(k));
        match (open, w >= 41) {
            (true, true) => "← collapse   Enter follow   F12 source",
            (false, true) => "→ expand   Enter follow   F12 source",
            (true, false) => "← fold  Enter go  F12 source",
            _ => "→ expand  Enter go  F12 source",
        }
    } else if active.is_some_and(|r| r.navigation.is_some()) {
        if active.is_some_and(|r| r.location.is_some()) {
            "Enter · follow   F12 · source"
        } else {
            "Enter · follow   ⌫ · back"
        }
    } else if state.pinned {
        "Space · resume following"
    } else if !state.filter.is_empty() {
        "Enter · go   Esc · clear"
    } else if state.trail.depth() > 0 {
        "⌫ · back   Ctrl+Home · root"
    } else if active.is_some_and(|r| r.kind == "section") {
        "Enter · fold   Right-click · more"
    } else if active.is_some() {
        "Enter · go   Right-click · more"
    } else {
        "Right-click · actions"
    };
    f.render_widget(
        Paragraph::new(format!(" {}", clip(footer, w.saturating_sub(1)))).style(muted),
        rect(area.height as usize - 1),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Tab, editor::Editor};
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    #[test]
    fn sidebar_filters_sections_and_ignores_invalid_rows() {
        let mut s = State {
            height: 3,
            outline: decode(json!([
                {"kind":"section","label":"Ports"},
                {"kind":"input","label":"clock","detail":"1 bit"},
                {"kind":"section","label":"Signals"},
                {"kind":"signal","label":"data","detail":"32 bits"},
                {"label":"bad\nline"}, {}
            ])),
            ..Default::default()
        };
        s.folded.insert("Signals".into());
        s.rebuild();
        assert_eq!(s.visible, [0, 1, 2]);
        s.filter = "32".into();
        s.rebuild();
        assert_eq!(s.visible, [2, 3]);
    }

    #[test]
    fn theme_and_navigation_follow_the_active_view() {
        use crate::app_theme::EditorTheme;
        let mut app = App::test_new();
        app.explorer_area = Some(Rect::new(0, 0, 38, 16));
        app.active_pane = ActivePane::Editor;
        let s = &mut app.custom_sidebar;
        s.views = ["Design", "Trace", "Tree", "Checks"]
            .into_iter()
            .map(|name| View {
                owner: "test".into(),
                id: name.into(),
                title: format!("RTL · {name}"),
                provider: "Test".into(),
                group: String::new(),
                description: String::new(),
                source_first: false,
                source_browser: false,
                file_lists: false,
                share_trail: false,
                language: Some("rtl".into()),
                inspect: true,
            })
            .collect();
        s.document = Some((1, 1));
        s.outline = decode(json!([
            {"kind":"section","label":"Ports","detail":"3"},
            {"kind":"input","label":"clock","detail":"1b"},
            {"kind":"output","label":"result","detail":"32b"},
            {"kind":"instance","label":"decode"},
            {"kind":"section","label":"Nets","collapsed":true},
            {"kind":"signal","label":"data"}
        ]));
        s.rebuild();
        assert_eq!(s.visible.len(), 5);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(38, 16)).unwrap();
        let mut palettes = Vec::new();
        for theme in [EditorTheme::Dark, EditorTheme::Light] {
            app.colors = theme.colors();
            term.draw(|f| draw(f, &mut app, f.area())).unwrap();
            let buffer = term.backend().buffer();
            let colors: Vec<_> = (4..=6).map(|y| buffer[(4, y)].fg).collect();
            println!("Port and instance colors {colors:?}");
            assert!(colors[0] != colors[1] && colors[0] != colors[2]);
            for y in 4..=6 {
                let cell = &buffer[(4, y)];
                assert!(crate::ui_colors::contrast_ratio(cell.fg, cell.bg).unwrap() >= 3.0);
            }
            palettes.push(colors);
        }
        assert_ne!(palettes[0], palettes[1]);
        click(&mut app, 34, 0);
        assert!(app.custom_sidebar.pinned);
        click(&mut app, 3, 7);
        assert_eq!(app.custom_sidebar.visible.len(), 6);
        click(&mut app, 12, 1);
        assert_eq!(app.custom_sidebar.current, 1);
        assert!(!app.custom_sidebar.pinned);
        for w in 1..36 {
            term.draw(|f| draw(f, &mut app, Rect::new(0, 0, w, 8)))
                .unwrap();
        }
    }

    pub(super) fn dump(id: &str, theme: &str, buffer: &ratatui::buffer::Buffer) {
        let cells = buffer
            .content()
            .iter()
            .map(|cell| {
                json!([
                    cell.symbol(),
                    format!("{:?}", cell.fg),
                    format!("{:?}", cell.bg),
                    cell.modifier.contains(Modifier::BOLD)
                ])
            })
            .collect::<Vec<_>>();
        println!("VIEW {id} {theme} {}", json!(cells));
    }

    fn wait(app: &mut App, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(app) {
            app.lsp_manager.poll();
            app.poll_custom_sidebar();
            assert!(
                app.lsp_manager.startup_errors.is_empty(),
                "{:?}",
                app.lsp_manager.startup_errors
            );
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timeout: {}",
                app.custom_sidebar.status
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn published_sidebar_supports_filter_focus_activation_and_unload() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let manifest = json!({
            "id":"sidebar-test","name":"Board","version":"1.0.0","apiVersion":"3",
            "main":"board.wat","sidebarViews":[{"id":"board","title":"Board"}]
        });
        std::fs::write(root.join("extension.json"), manifest.to_string()).unwrap();
        let data =
            r#"[{"kind":"section","label":"Builds"},{"label":"Passing"},{"label":"Failed"}]"#;
        let wat = format!(
            r#"(module
            (import "vtcode" "host_register_view" (func $publish (param i32 i32 i32 i32 i32 i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "boardBoard")
            (data (i32.const 16) "{}")
            (func (export "vtcode_activate") (result i32)
                i32.const 0 i32.const 5 i32.const 5 i32.const 5 i32.const 16 i32.const {}
                call $publish i32.const 0))"#,
            data.replace('"', r#"\22"#),
            data.len()
        );
        std::fs::write(root.join("board.wat"), wat).unwrap();
        let (found, notices) =
            crate::extension_manifest::discover_extensions(&[root.to_path_buf()]);
        let mut app = App::test_new();
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        assert!(app.has_custom_views(), "{notices:?}");
        assert!(app.extension_views()[0].views.is_empty());
        for pos in [
            crate::settings::ActivityBarPosition::Top,
            crate::settings::ActivityBarPosition::Left,
        ] {
            let area = Rect::new(0, 0, 34, 25);
            app.activity_bar_position = pos;
            app.activity_bar_area = Some(area);
            let buttons = app.extension_activity_buttons();
            let button = crate::ui_chrome::activity_layout(area, pos, &buttons)
                .regions
                .into_iter()
                .find(|(_, id)| *id == crate::ui_chrome::CUSTOM_ACTIVITY_INDEX)
                .unwrap()
                .0;
            assert_eq!(
                crate::ui_chrome::activity_item_at(&app, button.x, button.y),
                Some(crate::ui_chrome::CUSTOM_ACTIVITY_INDEX)
            );
        }
        app.activate_activity_item(crate::ui_chrome::CUSTOM_ACTIVITY_INDEX);
        assert_eq!(app.sidebar_view, SidebarView::Custom);
        assert_eq!(app.custom_sidebar.visible.len(), 3);
        key(&mut app, KeyCode::Char('f'), KeyModifiers::NONE);
        assert_eq!(app.custom_sidebar.visible, [0, 2]);
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(app.custom_sidebar.visible.len(), 3);
        app.explorer_area = Some(Rect::new(0, 1, 32, 12));
        app.custom_sidebar.height = 9;
        click(&mut app, 2, 3);
        assert_eq!(app.custom_sidebar.visible.len(), 1);
        app.extension_manager.records.clear();
        app.refresh_custom_views();
        assert_eq!(app.sidebar_view, SidebarView::Explorer);
    }

    #[test]
    fn grouped_navigation_remembers_subviews_and_separates_source_from_follow() {
        let mut app = App::test_new();
        app.explorer_area = Some(Rect::new(0, 0, 38, 19));
        let s = &mut app.custom_sidebar;
        for (group, name) in [
            ("Browse", "Outline"),
            ("Browse", "Hierarchy"),
            ("Signals", "Uses"),
            ("Signals", "Drivers & loads"),
            ("Signals", "Graph"),
            ("Review", "Checks"),
        ] {
            s.views.push(View {
                owner: "demo".into(),
                id: name.into(),
                group: group.into(),
                title: name.into(),
                provider: "Navigator".into(),
                description: "Open source".into(),
                source_first: name == "Graph",
                source_browser: false,
                file_lists: false,
                share_trail: group == "Signals",
                language: Some("demo".into()),
                inspect: true,
            });
        }
        s.groups = controls::groups(&s.views);
        assert_eq!(s.first_row(), 4);
        click_view(&mut app, "Graph");
        click_view(&mut app, "Hierarchy");
        click(&mut app, 17, 1);
        assert_eq!(app.custom_sidebar.current, 4);
        click(&mut app, 10, 0);
        assert_eq!(
            app.custom_sidebar.current, 4,
            "title is not a hidden switch"
        );
        let s = &mut app.custom_sidebar;
        s.trail = Trail::anchor(0, &json!({}));
        s.inspect = decode(
            json!([{"label":"sum","branch":"bit","navigation":{"push":"sum"},
            "location":{"uri":"file:///test.sv","range":{"start":{"line":2,"character":0},"end":{"line":2,"character":3}}}}]),
        );
        s.rebuild();
        assert!(s.row_target(0, 37, None) == RowTarget::Source);
        assert!(s.row_target(0, 37, Some(2)) == RowTarget::Branch);
        assert!(s.row_target(0, 37, Some(6)) == RowTarget::Source);
        assert!(s.row_target(0, 37, Some(31)) == RowTarget::Follow);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(64, 19)).unwrap();
        for width in 1..=64 {
            term.draw(|f| draw(f, &mut app, Rect::new(0, 0, width, 19)))
                .unwrap();
        }
        term.draw(|f| draw(f, &mut app, Rect::new(0, 0, 38, 19)))
            .unwrap();
        let buf = term.backend().buffer();
        let line = (0..37).map(|x| buf[(x, 4)].symbol()).collect::<String>();
        assert!(line.ends_with("↗ Follow ›  "), "{line}");
        click(&mut app, 31, 4);
        assert_eq!(app.custom_sidebar.trail.depth(), 1);
        let s = &mut app.custom_sidebar;
        s.pinned = true;
        s.select_view(2);
        assert!(s.pinned && s.trail.depth() == 1);
        assert_eq!(s.trail.anchor.as_ref().unwrap().1["view"], "Uses");
        s.select_view(0);
        assert!(!s.pinned && s.trail.anchor.is_none());
        s.trail = Trail::anchor(0, &json!({"view":"Outline","position":{"line":32}}));
        s.inspect = decode(json!([{"label":"3 reads","openView":"Uses"}]));
        s.views[2].owner = "other".into();
        assert!(s.row_target(0, 37, None) == RowTarget::Info);
        s.views[2].owner = "demo".into();
        s.pinned = true;
        s.rebuild();
        assert!(s.row_target(0, 37, None) == RowTarget::View(2));
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let s = &app.custom_sidebar;
        assert!(s.pinned && s.current == 2);
        assert_eq!(s.trail.anchor.as_ref().unwrap().1["position"]["line"], 32);
    }

    #[test]
    fn inspect_link_validation_and_history() {
        let mut state = State::default();
        state.trail = Trail::anchor(0, &json!({"view":"probe"}));
        state.inspect = decode(json!([
            {"label":"bad","navigation":{"push":"a\nb"}},
            {"label":"bad","navigation":{"back":0}},
            {"label":"ok","navigation":{"push":"next"}}
        ]));
        assert!(state.inspect[0].navigation.is_none() && state.inspect[1].navigation.is_none());
        state.filter = "ok".into();
        state.rebuild();
        state.navigate(state.inspect[2].navigation.clone().unwrap());
        assert_eq!(state.trail.tokens(), json!(["next"]));
        assert!(state.filter.is_empty());
        state.trail.pending = false;
        state.navigate(Navigation::Back(1));
        assert_eq!(state.filter, "ok");
        assert_eq!(state.trail.depth(), 0);
        state.invalidate();
        assert!(state.trail.anchor.is_none());
    }

    fn click_view(app: &mut App, id: &str) {
        let w = app.explorer_area.unwrap().width as usize - 1;
        let s = &app.custom_sidebar;
        let index = s.views.iter().position(|v| v.id == id).unwrap();
        let group = s.groups.iter().find(|g| g.views.contains(&index)).unwrap();
        if !group.views.contains(&s.current) {
            let header = Header::new(s, w);
            let x = (0..w)
                .find(|&x| header.at(x, 1) == Some(Control::Group(group.last)))
                .unwrap();
            click(app, x as u16, 1);
        }
        let header = Header::new(&app.custom_sidebar, w);
        let x = (0..w)
            .find(|&x| header.at(x, 2) == Some(Control::View(index)))
            .unwrap();
        click(app, x as u16, 2);
        assert_eq!(app.custom_sidebar.current, index);
    }

    fn settle(app: &mut App) {
        app.poll_custom_sidebar();
        wait(app, |a| {
            a.custom_sidebar.requests == [None; 2] && !a.custom_sidebar.trail.pending
        });
        assert!(!app.custom_sidebar.inspect.is_empty());
    }
    fn follow(app: &mut App, name: &str) {
        follow_in(app, name, "");
    }
    fn follow_in(app: &mut App, name: &str, suffix: &str) {
        let state = &mut app.custom_sidebar;
        let pos = state
            .visible
            .iter()
            .position(|&i| {
                let r = state.row(i);
                r.label == name
                    && matches!(r.navigation, Some(Navigation::Push(_)))
                    && (suffix.is_empty()
                        || r.location
                            .as_ref()
                            .is_some_and(|l| l.uri.as_str().ends_with(suffix)))
            })
            .unwrap_or_else(|| {
                panic!(
                    "missing {name}: {:?}",
                    state.inspect.iter().map(|r| &r.label).collect::<Vec<_>>()
                )
            });
        state.selected = pos;
        state.reveal();
        let start = Instant::now();
        key(app, KeyCode::Enter, KeyModifiers::SHIFT);
        settle(app);
        println!("Graph step {name} in {:?}", start.elapsed());
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.kind == "focus" && r.label == name)
        );
    }
    fn capture(app: &mut App, id: &str) {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(46, 22)).unwrap();
        for theme in [
            crate::app_theme::EditorTheme::Dark,
            crate::app_theme::EditorTheme::Light,
        ] {
            app.colors = theme.colors();
            term.draw(|f| draw(f, app, f.area())).unwrap();
            if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                dump(id, theme.syntax_theme_key(), term.backend().buffer());
            }
        }
    }
    #[test]
    #[ignore = "requires VTCODE_RTL_DIR and scratch/rtl-samples"]
    fn rtl_mixed_wasm() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scratch/rtl-samples");
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        assert_eq!(found.len(), 1, "{notices:?}");
        let mut app = App::test_new();
        app.explorer.root = root.clone();
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        assert!(
            app.lsp_manager.wasm_servers.contains_key("rtl"),
            "{notices:?}"
        );
        app.explorer_area = Some(Rect::new(0, 0, 46, 22));
        let graph = app
            .custom_sidebar
            .views
            .iter()
            .position(|v| v.id == "graph")
            .unwrap();
        for (src, needle) in [
            ("cocotb/toplevel.vhdl", "sv_to_vhdl_valid"),
            ("cocotb/toplevel.sv", "sv_to_vhdl_valid"),
            ("axis-uart/uart_tx.vhd", "baud_gen_enable"),
        ] {
            let path = root.join(src);
            let text = std::fs::read_to_string(&path).unwrap();
            let (line, decl) = text
                .lines()
                .enumerate()
                .find(|(_, s)| s.contains(needle))
                .unwrap();
            let mut ed = Editor::test_with_text(&text);
            ed.file_path = Some(path.clone());
            ed.set_cursor(line, decl.find(needle).unwrap());
            app.tabs = vec![Tab::new_file(ed)];
            app.active_tab = 0;
            let ed = &app.tabs[0].editor;
            app.lsp_manager
                .sync_document(&path, ed.content_version, ed.rope.clone());
            app.custom_sidebar.select_view(graph);
            app.custom_sidebar.invalidate();
            app.open_custom_views();
            wait(&mut app, |a| {
                !a.custom_sidebar.inspect.is_empty() && a.custom_sidebar.requests == [None; 2]
            });
            assert!(
                app.custom_sidebar
                    .inspect
                    .iter()
                    .any(|r| r.kind == "focus" && r.label == needle),
                "{src}"
            );
            if src.ends_with("vhd") {
                assert!(
                    app.custom_sidebar
                        .inspect
                        .iter()
                        .any(|r| r.label.contains("rising_edge"))
                );
                follow(&mut app, "enable");
                let ix = app
                    .custom_sidebar
                    .views
                    .iter()
                    .position(|v| v.id == "clocks")
                    .unwrap();
                app.custom_sidebar.select_view(ix);
                app.poll_custom_sidebar();
                wait(&mut app, |a| {
                    !a.custom_sidebar.outline.is_empty() && a.custom_sidebar.requests == [None; 2]
                });
                assert!(
                    app.custom_sidebar
                        .outline
                        .iter()
                        .any(|r| r.kind == "register" && r.label == "transmit_data")
                );
                capture(&mut app, "uart");
                continue;
            }
            let target = if src.ends_with(".vhdl") {
                "endian_swapper.sv"
            } else {
                "endian_swapper.vhdl"
            };
            let port = if src.ends_with(".vhdl") {
                "stream_out_valid"
            } else {
                "stream_in_valid"
            };
            let (line, mapping) = text
                .lines()
                .enumerate()
                .find(|(_, s)| s.contains(port) && s.contains(needle))
                .unwrap();
            let col = mapping.find(port).unwrap() as u32;
            assert!(app.lsp_manager.request_definition(&path, line as u32, col));
            wait(&mut app, |a| !a.lsp_manager.definition_locations.is_empty());
            assert_eq!(
                app.lsp_manager.definition_locations[0]
                    .uri
                    .to_file_path()
                    .unwrap(),
                root.join("cocotb").join(target)
            );
            assert!(app.lsp_manager.request_hover(&path, line as u32, col));
            wait(&mut app, |a| a.lsp_manager.hover_content.is_some());
            assert!(
                app.lsp_manager
                    .hover_content
                    .as_ref()
                    .unwrap()
                    .contains(port)
            );
            assert!(app.lsp_manager.request_semantic_tokens_full(&path));
            wait(&mut app, |a| {
                a.lsp_manager.semantic_tokens_response.is_some()
            });
            assert!(
                app.lsp_manager
                    .semantic_tokens_response
                    .take()
                    .unwrap()
                    .data
                    .len()
                    > 30
            );
            for (name, file) in [
                ("stream_out_valid", "endian_swapper.sv"),
                ("stream_in_valid", "endian_swapper.vhdl"),
            ] {
                let s = &mut app.custom_sidebar;
                s.selected = s
                    .visible
                    .iter()
                    .position(|&i| {
                        s.row(i).label == name
                            && s.row(i)
                                .location
                                .as_ref()
                                .is_some_and(|l| l.uri.as_str().ends_with(file))
                    })
                    .unwrap();
                key(&mut app, KeyCode::Right, KeyModifiers::NONE);
                settle(&mut app);
            }
            capture(
                &mut app,
                if src.ends_with(".vhdl") {
                    "mixed"
                } else {
                    "svtop"
                },
            );
            follow_in(&mut app, "stream_in_valid", "endian_swapper.vhdl");
            follow_in(&mut app, "stream_out_valid", "endian_swapper.vhdl");
            assert!(app.custom_sidebar.inspect.iter().any(|r| {
                r.kind == "focus"
                    && r.location
                        .as_ref()
                        .unwrap()
                        .uri
                        .as_str()
                        .ends_with("endian_swapper.vhdl")
            }));
            println!("RTL mixed path verified from {src}");
        }
    }

    /// The C/C++ Navigator's views, navigation, settings and diagnostics in
    /// the real app. Set VTCODE_DUMP_VIEWS to print the rendered sidebar.
    #[test]
    #[ignore = "requires VTCODE_CPP_DIR with a built C/C++ Navigator"]
    fn cpp_wasm_views() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let api = root.join("third/api/geo");
        std::fs::create_dir_all(&api).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(
            api.join("shape.h"),
            "#pragma once\nnamespace geo {\nstruct Point { double x, y; };\nclass Shape {\npublic:\n    virtual ~Shape() = default;\n    virtual double area() const = 0;\n};\nclass Circle : public Shape {\npublic:\n    Circle(Point c, double r) : center(c), radius(r) {}\n    double area() const override;\n    Point center;\n    double radius;\n};\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/shape.cpp"),
            "#include \"geo/shape.h\"\nnamespace geo {\ndouble Circle::area() const { return 3.14 * radius * radius; }\n}\n",
        )
        .unwrap();
        let main = root.join("src/main.cpp");
        let text = "#include \"geo/shape.h\"\n#include <memory>\n\nint main() {\n    auto circle = std::make_unique<geo::Circle>(geo::Point{1, 2}, 3.0);\n    double a = circle->area();\n    geo::Point p{0, 0};\n    p.z = 1;\n    return static_cast<int>(a + circle->radius);\n}\n";
        std::fs::write(&main, text).unwrap();
        let commands = serde_json::json!([{
            "directory": root.join("build"),
            "command": "c++ -std=c++20 -I../third/api -DGEO_FAST=1 -c ../src/main.cpp",
            "file": "../src/main.cpp"
        }]);
        std::fs::write(
            root.join("build/compile_commands.json"),
            commands.to_string(),
        )
        .unwrap();
        let dir = PathBuf::from(std::env::var_os("VTCODE_CPP_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        assert_eq!(found.len(), 1, "{notices:?}");
        let mut app = App::test_new();
        app.explorer.root = root.to_owned();
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        assert!(
            app.lsp_manager.wasm_servers.contains_key("cpp"),
            "{notices:?}"
        );
        app.explorer_area = Some(Rect::new(0, 0, 46, 22));
        let mut ed = Editor::test_with_text(text);
        ed.file_path = Some(main.clone());
        ed.set_cursor(4, text.lines().nth(4).unwrap().find("circle").unwrap());
        app.tabs = vec![Tab::new_file(ed)];
        app.active_tab = 0;
        let ed = &app.tabs[0].editor;
        app.lsp_manager
            .sync_document(&main, ed.content_version, ed.rope.clone());
        let select = |app: &mut App, id: &str| {
            let ix = app
                .custom_sidebar
                .views
                .iter()
                .position(|v| v.id == id)
                .unwrap();
            app.custom_sidebar.select_view(ix);
            app.custom_sidebar.invalidate();
            app.open_custom_views();
            app.poll_custom_sidebar();
            wait(app, |a| {
                (!a.custom_sidebar.inspect.is_empty() || !a.custom_sidebar.outline.is_empty())
                    && a.custom_sidebar.requests == [None; 2]
            });
        };
        // The class of the object under the cursor, through unique_ptr.
        select(&mut app, "class");
        let rows = &app.custom_sidebar.inspect;
        assert!(
            rows.iter()
                .any(|r| r.kind == "focus" && r.label == "geo::Circle"),
            "{:?}",
            rows.iter().map(|r| &r.label).collect::<Vec<_>>()
        );
        assert!(rows.iter().any(|r| r.label == "radius"));
        // Each view answers one request kind: nothing is listed twice.
        assert!(app.custom_sidebar.outline.is_empty());
        capture(&mut app, "cpp-class");
        select(&mut app, "uses");
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.kind == "info" && r.label.ends_with(" uses"))
        );
        capture(&mut app, "cpp-uses");
        select(&mut app, "calls");
        capture(&mut app, "cpp-calls");
        select(&mut app, "outline");
        assert!(app.custom_sidebar.inspect.is_empty());
        assert!(app.custom_sidebar.outline.iter().any(|r| r.label == "main"));
        capture(&mut app, "cpp-outline");
        select(&mut app, "class");
        // Follow the base class, then come back.
        follow(&mut app, "geo::Shape");
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.kind == "focus" && r.label == "geo::Shape")
        );
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.kind == "downstream" && r.label == "geo::Circle")
        );
        // Settings from build/compile_commands.json, outside the scanned tree.
        select(&mut app, "files");
        let rows: Vec<String> = app
            .custom_sidebar
            .outline
            .iter()
            .chain(app.custom_sidebar.inspect.iter())
            .map(|r| r.label.clone())
            .collect();
        assert!(rows.iter().any(|l| l == "GEO_FAST=1"), "{rows:?}");
        capture(&mut app, "cpp-files");
        // Definition across files and pulled diagnostics.
        let line = text.lines().nth(5).unwrap();
        assert!(
            app.lsp_manager
                .request_definition(&main, 5, line.find("area").unwrap() as u32)
        );
        wait(&mut app, |a| !a.lsp_manager.definition_locations.is_empty());
        assert!(
            app.lsp_manager.definition_locations[0]
                .uri
                .as_str()
                .ends_with("shape.cpp")
        );
        wait(&mut app, |a| {
            a.lsp_manager
                .diagnostics
                .get(&main)
                .is_some_and(|d| d.iter().any(|d| d.message.contains("No member named 'z'")))
        });
        println!("C/C++ Navigator views verified");
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR and nr_vdsp"]
    fn rtl_cps_wasm_graph() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scratch");
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        assert_eq!(found.len(), 1, "{notices:?}");
        let mut app = App::test_new();
        app.explorer.root = root.clone();
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        let path = root.join("nr_vdsp/TOP_nr_vdsp.sv");
        let source = std::fs::read_to_string(&path).unwrap();
        let (line, decl) = source
            .lines()
            .enumerate()
            .find(|(_, s)| s.ends_with(" M0_A_r;"))
            .unwrap();
        let mut ed = Editor::test_with_text(&source);
        ed.file_path = Some(path.clone());
        ed.set_cursor(line, decl.find("M0_A_r").unwrap());
        app.tabs = vec![Tab::new_file(ed)];
        app.active_tab = 0;
        let ed = &app.tabs[0].editor;
        app.lsp_manager
            .sync_document(&path, ed.content_version, ed.rope.clone());
        let index = app
            .custom_sidebar
            .views
            .iter()
            .position(|v| v.id == "graph")
            .unwrap_or_else(|| panic!("{notices:?}"));
        app.custom_sidebar.select_view(index);
        app.open_custom_views();
        wait(&mut app, |a| {
            !a.custom_sidebar.inspect.is_empty() && a.custom_sidebar.requests == [None; 2]
        });
        app.explorer_area = Some(Rect::new(0, 0, 46, 22));
        capture(&mut app, "graph");
        let expand = |app: &mut App, label: &str, mouse: bool| {
            let state = &mut app.custom_sidebar;
            let pos = state
                .visible
                .iter()
                .position(|&i| state.row(i).label == label && state.row(i).branch.is_some())
                .unwrap();
            state.selected = pos;
            let start = Instant::now();
            if mouse {
                click(app, 2, app.custom_sidebar.first_row() as u16 + pos as u16);
            } else {
                key(app, KeyCode::Right, KeyModifiers::NONE);
            }
            settle(app);
            println!("Graph step expand {label} in {:?}", start.elapsed());
        };
        expand(&mut app, "M0_A_r_o", true);
        expand(&mut app, "data", false);
        expand(&mut app, "M0_A_w_i", false);
        expand(&mut app, "wap_update_0", false);
        expand(&mut app, "M0_agen_fu_arg0", false);
        expand(&mut app, "i_arg0", false);
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.label == "cps_actions[94]" && r.depth == 3)
        );
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.label == "o_result" && r.depth == 2)
        );
        capture(&mut app, "branches");
        let s = &app.custom_sidebar;
        let pos = (s.selected, s.scroll);
        let open = s.trail.expanded.clone();
        click_view(&mut app, "flow");
        settle(&mut app);
        click_view(&mut app, "graph");
        settle(&mut app);
        let s = &app.custom_sidebar;
        assert_eq!(s.trail.expanded, open);
        assert_eq!((s.selected, s.scroll), pos);
        for ch in "[94]".chars() {
            key(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        let s = &app.custom_sidebar;
        assert_eq!(s.row(s.visible[s.selected]).label, "cps_actions[94]");
        assert!(s.visible.iter().any(|&i| s.row(i).label == "wap_update_0"));
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);

        // Time 100 real sidebar round trips with five other branches still
        // open. Exclude the sleep used by settle() for functional assertions.
        let s = &mut app.custom_sidebar;
        s.selected = s
            .visible
            .iter()
            .position(|&i| s.row(i).label == "i_arg0")
            .unwrap();
        let mut timings = Vec::new();
        for turn in 0..100 {
            let start = Instant::now();
            key(
                &mut app,
                if turn % 2 == 0 {
                    KeyCode::Left
                } else {
                    KeyCode::Right
                },
                KeyModifiers::NONE,
            );
            assert!(app.custom_sidebar.trail.pending);
            loop {
                app.lsp_manager.poll();
                app.poll_custom_sidebar();
                if app.custom_sidebar.requests == [None; 2] {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(8));
                std::thread::yield_now();
            }
            timings.push(start.elapsed());
            assert_eq!(app.custom_sidebar.trail.expanded.len(), 5 + turn % 2);
            assert!(
                app.custom_sidebar
                    .inspect
                    .iter()
                    .any(|r| r.label == "cps_actions[94]")
            );
        }
        timings.sort();
        println!(
            "Graph step 100 warm expansions/collapses: median {:?}, p95 {:?}, max {:?}",
            timings[49], timings[94], timings[99]
        );

        let pos = app
            .custom_sidebar
            .visible
            .iter()
            .position(|&i| app.custom_sidebar.row(i).label == "M0_A_r_o")
            .unwrap();
        app.custom_sidebar.selected = pos;
        key(&mut app, KeyCode::Left, KeyModifiers::NONE);
        settle(&mut app);
        assert_eq!(app.custom_sidebar.trail.expanded.len(), 2);
        assert!(app.custom_sidebar.inspect.iter().all(|r| r.label != "data"));

        for ch in "r_o".chars() {
            key(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        let pos = app
            .custom_sidebar
            .visible
            .iter()
            .position(|&i| app.custom_sidebar.row(i).label == "M0_A_r_o")
            .unwrap();
        let y = app.custom_sidebar.first_row() as u16 + pos as u16;
        // The separate Follow control is the only graph step on a source row.
        click(&mut app, 39, y);
        settle(&mut app);
        follow(&mut app, "data");
        capture(&mut app, "cross");
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.label.contains("posedge clock"))
        );
        follow(&mut app, "M0_A_w_i");
        follow(&mut app, "M0_A_w");
        follow(&mut app, "M0_ra");
        for _ in 0..3 {
            key(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
            settle(&mut app);
        }
        follow(&mut app, "wap_update_0");
        follow(&mut app, "cps_actions[94]");
        follow(&mut app, "cps_actions_o[94]");
        capture(&mut app, "decoder");
        let depth = app.custom_sidebar.trail.depth();
        for view in ["trace", "flow", "graph"] {
            click_view(&mut app, view);
            settle(&mut app);
            let s = &app.custom_sidebar;
            assert_eq!(s.trail.depth(), depth);
            assert!(
                s.inspect.iter().any(|r| r.label == "cps_actions_o[94]"),
                "lost bit in {view}"
            );
            assert!(
                s.inspect.iter().any(|r| r.source_line.is_some()),
                "missing source preview in {view}"
            );
            capture(&mut app, &format!("decoder-{view}"));
        }
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.label == "cps_valid_inst_s1")
        );
        assert_eq!(app.tabs[0].editor.cursor_line, line);
        key(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
        settle(&mut app);
        assert_eq!(app.custom_sidebar.filter, "r_o");
        assert_eq!(app.custom_sidebar.trail.expanded.len(), 2);
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        follow(&mut app, "M0_agen_fu_arg0");
        follow(&mut app, "i_arg0");
        follow(&mut app, "o_result");
        let s = &mut app.custom_sidebar;
        s.selected = s
            .visible
            .iter()
            .position(|&i| s.row(i).kind == "focus")
            .unwrap();
        key(&mut app, KeyCode::F(12), KeyModifiers::NONE);
        assert!(app.custom_sidebar.pinned);
        assert!(
            app.editor()
                .unwrap()
                .file_path
                .as_ref()
                .unwrap()
                .ends_with("M0_agen_fu.sv")
        );
        for view in ["trace", "graph"] {
            click_view(&mut app, view);
            settle(&mut app);
            assert!(app.custom_sidebar.pinned);
            assert!(
                app.custom_sidebar
                    .inspect
                    .iter()
                    .any(|r| r.label == "o_result")
            );
        }
        click(&mut app, 3, 0);
        settle(&mut app);
        assert!(
            app.custom_sidebar
                .inspect
                .iter()
                .any(|r| r.kind == "focus" && r.label == "i_arg0")
        );
    }
    #[test]
    fn hover_reserves_space_for_metadata_on_narrow_screens() {
        let rows = decode(
            json!([{"kind":"input","label":"port_with_a_long_generated_name_123456","detail":"Input · 1 bit"},
                               {"kind":"code","label":"input logic port_with_a_long_generated_name_123456"}]),
        );
        let colors = crate::app_theme::EditorTheme::Dark.colors();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(36, 8)).unwrap();
        term.draw(|f| {
            hover(&rows, &colors, 36).render(f, 0, 6);
        })
        .unwrap();
        let buf = term.backend().buffer();
        let line = (0..36).map(|x| buf[(x, 3)].symbol()).collect::<String>();
        assert!(
            line.contains("Input · 1 bit") && line.contains('…'),
            "{line}"
        );
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR and scratch/basecore_RV_fpga_top"]
    fn rtl_hover_wasm() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scratch");
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.explorer.root = root.clone();
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        assert!(app.has_custom_views(), "{notices:?}");
        let path = root.join("basecore_RV_fpga_top/FPGA_TOP_basecore_RV.sv");
        // Recreate the compact layout in the open buffer only.
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\r\n", "\n")
            .replace(
                ".clock(clock),\n      .reset(reset)",
                ".clock(clock), .reset(reset)",
            );
        let mut editor = Editor::test_with_text(&text);
        editor.file_path = Some(path.clone());
        editor.word_wrap = false;
        app.tabs = vec![Tab::new_file(editor)];
        app.active_tab = 0;
        app.active_pane = ActivePane::Editor;
        app.show_minimap = false;
        app.sticky_scroll = false;
        app.show_inlay_hints = true;
        let ed = &app.tabs[0].editor;
        app.lsp_manager
            .sync_document(&path, ed.content_version, ed.rope.clone());
        app.open_custom_views();
        wait(&mut app, |a| !a.custom_sidebar.outline.is_empty());
        // This wrapper references a core in a separate sibling directory.
        // The list beside it must be selected explicitly via the scope menu.
        app.explorer_area = Some(Rect::new(0, 0, 48, 24));
        let info = app.custom_sidebar.scope.as_ref().unwrap();
        assert_eq!(
            info.active,
            crate::lsp::wasm::Choice::Folder(path.parent().unwrap().to_owned())
        );
        assert_eq!(info.count, 1);
        let row = app.custom_sidebar.first_row() as u16 - 2;
        click(&mut app, 45, row);
        assert!(app.context_menu_active);
        app.context_menu_selected = app
            .context_menu_items
            .iter()
            .position(|item| item.label.contains("SYNTH_FILELIST.f"))
            .unwrap();
        app.context_menu_active = false;
        menu::execute(&mut app);
        wait(&mut app, |a| {
            !a.custom_sidebar.outline.is_empty() && a.custom_sidebar.scope.is_some()
        });
        let info = app.custom_sidebar.scope.as_ref().unwrap();
        assert!(matches!(info.active, crate::lsp::wasm::Choice::List(_)));
        assert!(info.count > 70);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(48, 24)).unwrap();
        term.draw(|f| draw(f, &mut app, f.area())).unwrap();
        let bar: String = (0..48)
            .map(|x| term.backend().buffer()[(x, row)].symbol())
            .collect();
        assert!(
            bar.contains("List") && bar.contains("SYNTH_FILELIST.f"),
            "{bar}"
        );
        let first = text
            .lines()
            .position(|l| l.contains(".clock(clock), .reset(reset)"))
            .unwrap();
        assert!(
            app.lsp_manager
                .request_inlay_hints(&path, first as u32, first as u32 + 20)
        );
        wait(&mut app, |a| a.lsp_manager.inlay_hints_dirty);
        app.lsp_inlay_hints = app
            .lsp_manager
            .inlay_hints
            .iter()
            .filter_map(|h| {
                let lsp_types::InlayHintLabel::String(label) = &h.label else {
                    return None;
                };
                Some(crate::app::InlayHintDisplay::new(
                    h.position.line,
                    h.position.character,
                    label.clone(),
                    h.kind,
                ))
            })
            .collect();
        for (id, needle, width, role) in [
            ("scalar", ".clock(clock)", "1 bit", "input"),
            ("bus", ".GPIO_out(", "32 bits", "output"),
        ] {
            let (line, binding) = text
                .lines()
                .enumerate()
                .find(|(_, l)| l.contains(needle))
                .unwrap();
            let col = binding.find(needle).unwrap() + 1;
            app.tabs[0].editor.set_cursor(line, col);
            app.tabs[0].editor.scroll_offset = first - 12;
            assert!(
                app.lsp_manager
                    .request_hover(&path, line as u32, col as u32)
            );
            wait(&mut app, |a| a.lsp_manager.hover_content.is_some());
            let rows = &app.lsp_manager.hover_rows;
            assert_eq!(rows[0].kind, role);
            assert!(rows[0].detail.contains(width), "{rows:?}");
            assert!(
                rows.iter().any(|r| r.label.contains("inst_basecore_RV")),
                "{rows:?}"
            );
            app.lsp_hover_active = true;
            app.lsp_hover_line = line;
            app.lsp_hover_col = col;
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(108, 24)).unwrap();
            for theme in [
                crate::app_theme::EditorTheme::Dark,
                crate::app_theme::EditorTheme::Light,
            ] {
                app.colors = theme.colors();
                term.draw(|f| {
                    crate::ui_editor::draw_editor(f, &mut app, f.area());
                    crate::ui_dialogs::draw_lsp_hover(f, &app);
                })
                .unwrap();
                let buf = term.backend().buffer();
                let screen = (0..24)
                    .map(|y| (0..108).map(|x| buf[(x, y)].symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    screen.contains(width) && screen.contains("inst_basecore_RV"),
                    "{screen}"
                );
                if id == "scalar" {
                    let hints = screen
                        .lines()
                        .find(|s| s.contains(".clock(clock)"))
                        .unwrap()
                        .split(".reset(reset),")
                        .nth(1)
                        .unwrap();
                    assert!(
                        hints.contains("clock") && hints.contains("reset") && hints.contains("1b"),
                        "{screen}"
                    );
                }
                if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                    dump(id, theme.syntax_theme_key(), buf);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR and scratch/basecore_RV"]
    fn rtl_semantic_wasm_same_version_navigation() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scratch/basecore_RV");
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.explorer.root = root.clone();
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        assert!(app.has_custom_views(), "{notices:?}");
        app.tabs.clear();
        app.last_edit_time = Instant::now() - Duration::from_secs(2);
        app.show_semantic_tokens = true;
        app.show_minimap = false;
        app.sticky_scroll = false;
        app.show_inlay_hints = false;
        app.active_pane = ActivePane::Editor;
        app.semantic_theme_colors = Some(crate::semantic_theme::SemanticTheme::from_iter([
            ("parameter".into(), (245, 134, 31)),
            ("variable".into(), (82, 195, 244)),
        ]));
        for file in ["control/Decoder.sv", "TOP_basecore_RV.sv"] {
            let path = root.join(file);
            let mut ed = Editor::test_with_text(&std::fs::read_to_string(&path).unwrap());
            ed.file_path = Some(path.clone());
            ed.content_version = 1;
            ed.set_cursor(431, 10);
            ed.scroll_offset = 411;
            ed.word_wrap = false;
            app.lsp_manager.sync_document(&path, 1, ed.rope.clone());
            app.tabs.push(Tab::new_file(ed));
        }
        let await_tokens = |app: &mut App, tab| {
            app.active_tab = tab;
            let start = Instant::now();
            loop {
                crate::app_lsp_poll::poll_lsp(app, &mut false);
                app.poll_background_results();
                if !app.lsp_semantic_tokens.is_empty()
                    && app
                        .lsp_semantic_target
                        .as_ref()
                        .is_some_and(|t| t.matches(app.editor().unwrap()))
                {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "semantic tokens: {tab}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        await_tokens(&mut app, 0);
        for line in [417, 424, 431] {
            assert!(
                app.lsp_semantic_tokens
                    .iter()
                    .any(|t| t.line == line && t.start_char == 54)
            );
        }
        app.active_tab = 1;
        let ed = app.editor().unwrap();
        let rope = ed.rope.clone();
        let path = ed.file_path.clone().unwrap();
        let job = app
            .highlighter
            .prepare_job(
                &rope,
                &path,
                1,
                None,
                400..450,
                None,
                app.syntax_theme.as_str(),
            )
            .unwrap();
        let (syntaxes, themes) = app.highlighter.shared_sets();
        app.highlighter
            .apply_batch(job.run(&rope, &syntaxes, &themes, || false));
        let paint = |app: &mut App, id: &str| {
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 25)).unwrap();
            term.draw(|f| crate::ui_editor::draw_editor(f, app, f.area()))
                .unwrap();
            let area = app.code_area.unwrap();
            let buf = term.backend().buffer();
            let row = area.y + (424 - app.editor().unwrap().scroll_offset) as u16;
            assert_eq!(buf[(area.x + 54, row)].symbol(), "-");
            let comment = buf[(area.x + 7, row)].fg;
            assert!(
                (8..80).all(|x| buf[(area.x + x, row)].fg == comment),
                "stale colors on line 425: {id}"
            );
            for line in [418, 432] {
                let text = rope.line(line - 1).to_string();
                let start = text.find("] ").unwrap() as u16 + 2;
                let end = text.find(';').unwrap() as u16;
                let y = area.y + (line - 1 - app.editor().unwrap().scroll_offset) as u16;
                let signal = buf[(area.x + start, y)].fg;
                assert_ne!(signal, comment);
                assert!(
                    (start..end).all(|x| buf[(area.x + x, y)].fg == signal),
                    "partial identifier coloring on line {line}: {id}"
                );
                if id == "top" {
                    assert_eq!(signal, ratatui::style::Color::Rgb(82, 195, 244));
                }
            }
            if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                dump(id, "dark-plus", buf);
            }
        };
        paint(&mut app, "first-frame");
        await_tokens(&mut app, 1);
        assert!(!app.lsp_semantic_tokens.iter().any(|t| t.line == 424));
        paint(&mut app, "top");
        await_tokens(&mut app, 0);
        assert!(
            app.lsp_semantic_tokens
                .iter()
                .any(|t| t.line == 424 && t.start_char == 54)
        );
    }

    /// Clicks through a chip whose modules sit in folders of their own, among
    /// thousands of sources that have nothing to do with it.
    #[test]
    #[ignore = "requires VTCODE_RTL_DIR"]
    fn rtl_design_across_folders_wasm() {
        let project = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(project.path()).unwrap();
        let root = lsp_types::Url::from_file_path(root)
            .unwrap()
            .to_file_path()
            .unwrap();
        let write = |name: &str, text: &str| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let fifo = write(
            "ip/fifo/rtl/fifo.sv",
            "module fifo #(parameter W = 8) (\n  input  logic clk,\n  input  logic [W-1:0] din,\n  output logic [W-1:0] dout\n);\n  always_ff @(posedge clk) begin : store\n    dout <= din;\n  end\nendmodule\n",
        );
        let core = write(
            "rtl/core/core.sv",
            "module core import bus_pkg::*; (input logic clk, input req_t req, output logic [31:0] q);\n  logic [31:0] a, sum;\n  logic carry;\n  fifo #(.W(32)) u_in (.clk, .din(req.data), .dout(a));\n  fifo #(.W(32)) u_out (clk, sum, q);\n  always_comb begin\n    {carry, sum} = a + 32'd1;\n    if (!req.valid) sum = '0;\n  end\nendmodule\n",
        );
        let pkg = write(
            "rtl/pkg/bus_pkg.sv",
            "package bus_pkg;\n  typedef struct packed {\n    logic valid;\n    logic [31:0] data;\n  } req_t;\nendpackage\n",
        );
        let top = write(
            "rtl/top/soc_top.sv",
            "module soc_top (input logic clk, output logic [31:0] q0, q1);\n  bus_pkg::req_t req;\n  assign req = '1;\n  core u_core0 (.clk, .req(req), .q(q0));\n  core u_core1 (.clk, .req(req), .q(q1));\nendmodule\n",
        );
        let tb = write(
            "tb/tb_top.sv",
            "module tb_top;\n  logic clk; logic [31:0] q0, q1;\n  soc_top dut (.*);\nendmodule\n",
        );
        for i in 0..3000 {
            write(
                &format!("other/block{}/unit{i}.sv", i % 40),
                &format!(
                    "module unit{i}(input clk, output reg q);\n  always @(posedge clk) q <= ~q;\nendmodule\n{}",
                    "// padding of a usual file\n".repeat(60)
                ),
            );
        }
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.explorer.root = root.clone();
        app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        let settle = |app: &mut App, done: &dyn Fn(&App) -> bool| {
            let start = Instant::now();
            loop {
                let mut redraw = false;
                app.poll_background_results();
                crate::app_lsp_poll::poll_lsp(app, &mut redraw);
                app.poll_custom_sidebar();
                if done(app) {
                    return start.elapsed();
                }
                assert!(
                    start.elapsed() < Duration::from_secs(30),
                    "timeout: {} {:?}",
                    app.custom_sidebar.status,
                    app.lsp_manager.startup_errors
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let place = |app: &mut App, path: &std::path::Path, needle: &str| {
            app.open_file(path);
            let text = std::fs::read_to_string(path).unwrap();
            let skip = needle.find('|').unwrap_or(0);
            let at = text.find(&needle.replacen('|', "", 1)).unwrap() + skip;
            let line = text[..at].matches('\n').count();
            let col = at - text[..at].rfind('\n').map_or(0, |i| i + 1);
            settle(app, &|a| !a.editor().unwrap().bg_loading);
            let ed = app.editor_mut().unwrap();
            ed.set_cursor(line, col);
            let (version, rope) = (ed.content_version, ed.rope.clone());
            app.lsp_manager.sync_document(path, version, rope);
            settle(app, &|a| {
                a.lsp_manager.clients.iter().any(|c| c.initialized)
            });
        };
        // Every answer as `file:line`, from the picker or the editor.
        let go = |app: &mut App, path: &std::path::Path, needle: &str, command: &str| {
            place(app, path, needle);
            app.execute_palette_command(command);
            let time = settle(app, &|a| !a.lsp_goto_pending && !a.lsp_references_pending);
            settle(app, &|a| !a.editor().unwrap().bg_loading);
            let found: Vec<String> = if app.locations.active {
                app.locations
                    .entries
                    .iter()
                    .map(|e| e.place.clone())
                    .collect()
            } else {
                let ed = app.editor().unwrap();
                let name = ed.file_path.as_ref().unwrap().file_name().unwrap();
                vec![format!("{}:{}", name.to_string_lossy(), ed.cursor_line + 1)]
            };
            println!("{needle:<24} {command:<22} {time:>8.1?} {found:?}");
            found
        };
        let definition = "go_to_definition";
        // From the open child to instances two folders away.
        assert_eq!(
            go(&mut app, &fifo, "module |fifo", definition),
            ["core.sv:4", "core.sv:5"]
        );
        let render = |app: &mut App, name: &str| {
            for (theme, colors) in [("dark", None), ("light", Some(()))] {
                if colors.is_some() {
                    app.colors = crate::app_theme::EditorTheme::Light.colors();
                }
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
                terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
                if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                    println!("{name} {theme}\n{}", terminal.backend());
                }
            }
        };
        render(&mut app, "picker");
        app.locations.close();
        assert_eq!(
            go(&mut app, &fifo, "|din,", definition),
            ["core.sv:4", "core.sv:5"]
        );
        app.locations.close();
        assert_eq!(
            go(&mut app, &core, "module |core", definition),
            ["soc_top.sv:4", "soc_top.sv:5"]
        );
        app.locations.close();
        assert_eq!(
            go(&mut app, &core, "|fifo #(.W(32)) u_in", definition),
            ["fifo.sv:1"]
        );
        assert_eq!(go(&mut app, &core, "= |a + 32", definition), ["core.sv:2"]);
        assert_eq!(
            go(&mut app, &core, "[31:0] |a, sum", definition),
            ["core.sv:4"]
        );
        assert_eq!(
            go(&mut app, &core, "a, |sum", definition),
            ["core.sv:7", "core.sv:8"]
        );
        app.locations.close();
        assert_eq!(
            go(&mut app, &core, "(clk, |sum, q)", "go_to_implementation"),
            ["core.sv:7", "core.sv:8"]
        );
        app.locations.close();
        assert_eq!(go(&mut app, &core, "[31:0] |q)", definition), ["core.sv:5"]);
        assert_eq!(
            go(&mut app, &core, "(!req.|valid)", definition),
            ["bus_pkg.sv:3"]
        );
        assert_eq!(
            go(&mut app, &pkg, "[31:0] |data", definition),
            ["core.sv:4"]
        );
        assert_eq!(go(&mut app, &top, "|soc_top", definition), ["tb_top.sv:3"]);
        assert_eq!(
            go(&mut app, &tb, "|soc_top dut", definition),
            ["soc_top.sv:1"]
        );
        assert_eq!(
            go(&mut app, &fifo, "[W-1:0] |din", "find_references"),
            ["fifo.sv:3", "fifo.sv:7", "core.sv:4", "core.sv:5"]
        );
        app.locations.close();
        // Nothing unrelated was loaded for all this.
        let scope = &app.lsp_manager.wasm_scopes["rtl"];
        assert!(scope.count < 20, "{}", scope.count);

        // The hover card links to the assignments.
        place(&mut app, &core, "a, |sum");
        app.keyboard_hover = true;
        assert!(app.lsp_manager.request_hover(&core, 1, 18));
        settle(&mut app, &|a| a.lsp_manager.hover_content.is_some());
        let rows = &app.lsp_manager.hover_rows;
        assert!(
            rows.iter()
                .any(|r| r.kind == "write" && r.location.is_some()),
            "{rows:?}"
        );
        app.lsp_hover_active = true;
        app.lsp_hover_line = 1;
        app.lsp_hover_col = 18;
        render(&mut app, "hover");
        app.dismiss_lsp_hover();

        // The hierarchy opens level by level.
        place(&mut app, &fifo, "|dout <= din");
        let tree = app
            .custom_sidebar
            .views
            .iter()
            .position(|v| v.id == "hierarchy")
            .unwrap();
        app.custom_sidebar.select_view(tree);
        app.explorer_area = Some(Rect::new(0, 0, 44, 28));
        app.show_explorer = true;
        app.open_custom_views();
        let ready = |a: &App| {
            !a.custom_sidebar.inspect.is_empty()
                && a.custom_sidebar.requests == [None; 2]
                && !a.custom_sidebar.trail.pending
        };
        settle(&mut app, &ready);
        for name in ["core", "soc_top"] {
            let state = &mut app.custom_sidebar;
            let index = state
                .inspect
                .iter()
                .position(|r| r.label == name && r.branch.is_some())
                .unwrap_or_else(|| panic!("{name}: {:?}", state.inspect));
            state.toggle_branch(index);
            settle(&mut app, &ready);
        }
        let labels: Vec<_> = app
            .custom_sidebar
            .inspect
            .iter()
            .map(|r| (r.depth, r.label.as_str(), r.detail.as_str()))
            .collect();
        assert!(labels.contains(&(2, "tb_top", "dut")), "{labels:?}");
        render(&mut app, "hierarchy");
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR"]
    fn rtl_scope_sources_wasm() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        // A misleading list beside the top level must have no effect by default.
        let top = root.join("top.sv");
        let child = root.join("child.sv");
        let source = "module top; child u(.clk(clk)); endmodule";
        std::fs::write(&top, source).unwrap();
        std::fs::write(&child, "module child(input clk); endmodule").unwrap();
        std::fs::write(root.join("FILELIST.f"), "top.sv\nmissing.sv\n").unwrap();
        std::fs::write(root.join("other.f"), "child.sv\n").unwrap();
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.explorer.root = root.to_owned();
        app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        assert!(app.has_custom_views());
        let mut ed = Editor::test_with_text(source);
        ed.file_path = Some(top.clone());
        app.lsp_manager
            .sync_document(&top, ed.content_version, ed.rope.clone());
        app.tabs = vec![Tab::new_file(ed)];
        app.active_tab = 0;
        app.explorer_area = Some(Rect::new(0, 0, 44, 22));
        app.open_custom_views();
        wait(&mut app, |a| {
            a.custom_sidebar.scope.is_some() && !a.custom_sidebar.outline.is_empty()
        });
        let choose = |app: &mut App, label: &str| {
            key(app, KeyCode::Char('s'), KeyModifiers::ALT);
            assert!(app.context_menu_active);
            app.context_menu_selected = app
                .context_menu_items
                .iter()
                .position(|i| i.label.contains(label))
                .unwrap();
            app.context_menu_active = false;
            menu::execute(app);
            wait(app, |a| {
                a.custom_sidebar.scope.is_some() && !a.custom_sidebar.outline.is_empty()
            });
        };
        let hint_count = |app: &mut App| {
            app.lsp_manager.inlay_hints_dirty = false;
            assert!(app.lsp_manager.request_inlay_hints(&top, 0, 1));
            wait(app, |a| a.lsp_manager.inlay_hints_dirty);
            app.lsp_manager.inlay_hints.len()
        };
        assert_eq!(hint_count(&mut app), 1);
        app.lsp_manager.sync_document_owned(
            &child,
            1,
            "module child(input [7:0] clk); endmodule".into(),
        );
        choose(&mut app, "FILELIST.f");
        let scope = app.custom_sidebar.scope.as_ref().unwrap();
        // The open child stays next to the listed source; `missing.sv` does not
        // exist.
        assert_eq!((scope.count, scope.skipped), (2, 1));
        assert_eq!(hint_count(&mut app), 1);
        choose(&mut app, "Workspace");
        assert_eq!(hint_count(&mut app), 1);
        let lsp_types::InlayHintLabel::String(label) = &app.lsp_manager.inlay_hints[0].label else {
            panic!()
        };
        assert!(label.contains("8b"), "{label}");
        choose(&mut app, "other.f");
        let info = app.custom_sidebar.scope.as_ref().unwrap();
        assert!(info.warning.is_some());
        assert_eq!(
            info.active,
            crate::lsp::wasm::Choice::Folder(root.to_owned())
        );
        assert_eq!(hint_count(&mut app), 1);
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR with a built RTL Navigator"]
    fn rtl_remote_sources_wasm() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let design = root.join("design space %");
        std::fs::create_dir(&design).unwrap();
        let top = "module top;\n  child u_child();\nendmodule\n";
        std::fs::write(design.join("top.sv"), top).unwrap();
        std::fs::write(design.join("child.sv"), "module child; endmodule\n").unwrap();
        std::fs::write(root.join("only.f"), "design space %/child.sv\n").unwrap();
        std::fs::write(root.join("unrelated.sv"), "module ignored; endmodule").unwrap();
        let remote = crate::remote::workspace::Workspace::new(crate::remote::tests::connection(
            root,
            Default::default(),
            Default::default(),
        ));
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.tabs.clear();
        app.explorer.root = remote.view_root.clone();
        app.remote_workspace = Some(remote.clone());
        app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        app.explorer_area = Some(Rect::new(0, 0, 45, 24));
        app.open_custom_views();
        assert!(app.lsp_manager.wasm_servers.contains_key("rtl"));
        let child = remote.target_key("design space %/child.sv").unwrap();
        let top_key = remote.target_key("design space %/top.sv").unwrap();
        let list = remote.target_key("only.f").unwrap();
        assert_eq!(source_name(child.parent().unwrap()), "design space %");
        assert_eq!(
            source_label(&child, &remote.view_root),
            "design space %/child.sv"
        );
        assert!(!app.lsp_manager.select_wasm_scope(
            "rtl",
            None,
            crate::lsp::wasm::Choice::Folder(remote.target_key("/outside").unwrap()),
            true,
        ));
        assert!(
            app.lsp_manager
                .ensure_client_for_file(&design.join("top.sv"))
                .is_none()
        );
        for (is_list, path, count) in [
            (true, list.as_path(), 1),
            (false, child.parent().unwrap(), 2),
        ] {
            menu::pick_sources(&mut app, is_list);
            assert!(app.folder_browser_remote().is_some());
            // The host's root is canonical. Type another spelling of it, as a
            // linked home folder would give; the host resolves it.
            let display = remote.display_path(path).unwrap();
            app.folder_browser.folder = if remote.windows_paths() {
                display.to_lowercase()
            } else {
                display
            };
            app.confirm_folder_browser();
            app.wait_for_background(Duration::from_secs(10), |a| {
                !a.change_dir_active || a.folder_browser.error.is_some()
            });
            assert!(!app.change_dir_active, "{:?}", app.folder_browser.error);
            wait(&mut app, |app| {
                let s = &app.custom_sidebar;
                s.requests == [None; 2]
                    && s.scope
                        .as_ref()
                        .is_some_and(|scope| scope.count == count && scope.active.path() == path)
                    && s.outline.iter().filter(|r| r.location.is_some()).count() == count
            });
            assert!(app.tabs.is_empty());
            assert!(
                app.custom_sidebar
                    .outline
                    .iter()
                    .any(|row| row.label == "child.sv"
                        && row.location.as_ref().unwrap().uri.to_file_path().unwrap() == child)
            );
            if is_list {
                std::fs::write(
                    root.join("only.f"),
                    "design space %/child.sv\ndesign space %/top.sv\n",
                )
                .unwrap();
                key(&mut app, KeyCode::F(5), KeyModifiers::NONE);
                wait(&mut app, |a| {
                    a.custom_sidebar
                        .scope
                        .as_ref()
                        .is_some_and(|s| s.active.path() == list && s.count == 2)
                });
            }
        }
        // The live editor and a newly changed closed file must both take
        // precedence over the original remote snapshot.
        let changed = "module top;\n  renamed u_child();\nendmodule\n";
        std::fs::write(
            design.join("child.sv"),
            "// updated\nmodule renamed; endmodule\n",
        )
        .unwrap();
        assert!(app.lsp_manager.refresh_wasm_sources(
            &[crate::background::WorkspacePathChange {
                path: child.clone(),
                is_dir: false,
                exists: true,
                modified: None,
                len: None,
                observed_at: Instant::now()
            }],
            false
        ));
        let mut ed = Editor::test_with_text(changed);
        ed.file_path = Some(top_key.clone());
        app.lsp_manager
            .sync_document(&top_key, ed.content_version, ed.rope.clone());
        app.tabs.push(Tab::new_file(ed));
        app.active_tab = 0;
        app.poll_custom_sidebar();
        wait(&mut app, |a| {
            a.custom_sidebar.scope.as_ref().is_some_and(|info| {
                info.file.as_ref() == Some(&top_key)
                    && info.options.iter().any(|c| c.path() == list)
            })
        });
        assert!(app.lsp_manager.request_definition(&top_key, 1, 3));
        wait(&mut app, |a| !a.lsp_manager.definition_locations.is_empty());
        let location = app.lsp_manager.definition_locations[0].clone();
        assert_eq!(location.uri.to_file_path().unwrap(), child);
        assert_eq!(location.range.start.line, 1);
        assert!(jump(&mut app, &location));
        app.wait_for_background(Duration::from_secs(10), |a| {
            a.editor().is_some_and(|ed| !ed.bg_loading)
        });
        assert!(
            app.editor()
                .unwrap()
                .rope
                .to_string()
                .contains("module renamed")
        );
        assert_eq!(app.editor().unwrap().cursor_line, 1);
        // Restart with open files, as after a reconnect. The default source
        // folder should start indexing without a trip through the picker.
        app.refresh_language_servers(true);
        app.flush_lsp_document_syncs();
        wait(&mut app, |a| {
            a.lsp_manager
                .wasm_scopes
                .get("rtl")
                .is_some_and(|scope| scope.count == 2 && scope.active.path() == remote.view_root)
        });
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR with a source browser view"]
    fn rtl_files_without_an_editor_wasm() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let design = root.join("design");
        std::fs::create_dir(&design).unwrap();
        let top = design.join("top.sv");
        let child = design.join("child.sv");
        let list = root.join("only.f");
        std::fs::write(&top, "module top; endmodule").unwrap();
        std::fs::write(&child, "module child; endmodule").unwrap();
        std::fs::write(&list, "design/child.sv\n").unwrap();
        std::fs::write(root.join("unrelated.sv"), "module ignored; endmodule").unwrap();
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.tabs.clear();
        app.explorer.root = root.to_owned();
        app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        app.explorer_area = Some(Rect::new(0, 0, 45, 24));
        app.open_custom_views();
        assert!(app.custom_sidebar.file_browser());
        assert!(app.lsp_manager.clients.is_empty());
        let y = app.custom_sidebar.scope_row() as u16;
        // The entire row opens Files, apart from the source menu on the right.
        click(&mut app, 21, y);
        assert!(!app.custom_sidebar.file_browser());
        click(&mut app, 2, y);
        assert!(app.custom_sidebar.file_browser());
        let ready = |app: &mut App, count| {
            wait(app, |a| {
                let s = &a.custom_sidebar;
                s.requests == [None; 2]
                    && s.scope.as_ref().is_some_and(|scope| scope.count == count)
                    && s.outline.iter().filter(|r| r.location.is_some()).count() == count
            })
        };
        click(&mut app, 33, y + 1);
        assert!(app.change_dir_active && app.folder_browser.source.is_some());
        app.folder_browser.folder = list.display().to_string();
        app.confirm_folder_browser();
        ready(&mut app, 1);
        assert_eq!(app.custom_sidebar.outline[0].label, "child.sv");
        assert_eq!(app.custom_sidebar.outline[0].kind, "file");
        assert!(app.tabs.is_empty());
        assert!(app.lsp_manager.last_notified_version.is_empty());
        std::fs::write(&list, "design/child.sv\ndesign/top.sv\n").unwrap();
        key(&mut app, KeyCode::F(5), KeyModifiers::NONE);
        ready(&mut app, 2);
        click(&mut app, 4, y + 1);
        app.folder_browser.folder = design.display().to_string();
        app.confirm_folder_browser();
        ready(&mut app, 2);
        assert_eq!(
            app.custom_sidebar.scope.as_ref().unwrap().active.path(),
            design
        );
        assert!(app.tabs.is_empty());
        assert_eq!(app.lsp_manager.clients.len(), 1);
        let mut ed = Editor::test_with_text("module top; endmodule");
        ed.file_path = Some(top.clone());
        app.lsp_manager
            .sync_document(&top, ed.content_version, ed.rope.clone());
        app.tabs.push(Tab::new_file(ed));
        app.active_tab = 0;
        app.poll_custom_sidebar();
        ready(&mut app, 2);
        assert!(
            app.custom_sidebar
                .outline
                .iter()
                .any(|r| r.kind == "focus" && r.label == "top.sv")
        );
        app.lsp_manager.did_close(&top);
        app.tabs.clear();
        app.poll_custom_sidebar();
        ready(&mut app, 2);
        assert!(app.custom_sidebar.outline.iter().all(|r| r.kind == "file"));
        assert_eq!(app.lsp_manager.clients.len(), 1);
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR with a source browser view"]
    fn rtl_source_picker_wasm() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let design = root.join("core");
        let other = root.join("another design");
        let lists = root.join("source lists");
        for dir in [&design, &other, &lists] {
            std::fs::create_dir(dir).unwrap();
        }
        let top = design.join("top.sv");
        let source = "module top; endmodule";
        std::fs::write(&top, source).unwrap();
        std::fs::write(other.join("other.sv"), "module other; endmodule").unwrap();
        std::fs::write(other.join("ignore.sv"), "module ignored; endmodule").unwrap();
        std::fs::write(lists.join("only.f"), "../another design/other.sv\n").unwrap();
        std::fs::write(lists.join("bad.f"), "+incdir+test\n").unwrap();
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.explorer.root = root.to_owned();
        app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        let mut ed = Editor::test_with_text(source);
        ed.file_path = Some(top.clone());
        app.lsp_manager
            .sync_document(&top, ed.content_version, ed.rope.clone());
        app.tabs = vec![Tab::new_file(ed)];
        app.active_tab = 0;
        app.explorer_area = Some(Rect::new(0, 0, 45, 26));
        let files = app
            .custom_sidebar
            .views
            .iter()
            .position(|v| v.source_browser)
            .unwrap();
        app.custom_sidebar.select_view(files);
        app.open_custom_views();
        let ready = |app: &mut App| {
            wait(app, |a| {
                let s = &a.custom_sidebar;
                s.scope.is_some() && s.requests == [None; 2] && !s.outline.is_empty()
            })
        };
        let names = |app: &App| {
            app.custom_sidebar
                .outline
                .iter()
                .filter(|row| row.location.is_some())
                .map(|r| r.label.clone())
                .collect::<Vec<_>>()
        };
        let pick = |app: &mut App, list: bool| {
            let y = app.custom_sidebar.scope_row() as u16 + 1;
            click(app, if list { 33 } else { 5 }, y);
            assert!(app.change_dir_active && app.folder_browser.source.is_some());
            assert_eq!(
                app.folder_browser.mode == crate::folder_browser::Mode::OpenFile,
                list
            );
        };
        let submit = |app: &mut App, path: &std::path::Path| {
            app.folder_browser.folder = format!("\"{}\"", path.display());
            app.confirm_folder_browser();
        };
        ready(&mut app);
        assert_eq!(names(&app), ["top.sv"]);
        for width in [22, 30, 44, 65] {
            let header = Header::new(&app.custom_sidebar, width);
            let y = app.custom_sidebar.scope_row();
            assert!(matches!(header.at(1, y), Some(Control::Files(_))));
            assert!(matches!(header.at(width - 1, y), Some(Control::Sources)));
            assert!(matches!(header.at(1, y + 1), Some(Control::PickFolder)));
            assert!(matches!(
                header.at(width - 1, y + 1),
                Some(Control::PickList)
            ));
            assert!(matches!(header.at(1, y + 2), Some(Control::Filter)));
        }
        pick(&mut app, false);
        // Filtering runs again when the background listing arrives. The first
        // keystroke must still replace the default directory at that point.
        app.filter_folder_browser();
        assert_eq!(app.folder_browser.folder_anchor, Some(0));
        app.folder_browser.folder = "../another design".into();
        app.filter_folder_browser();
        assert_eq!(app.folder_browser.folder, "../another design");
        submit(&mut app, root.parent().unwrap());
        assert!(app.change_dir_active && app.folder_browser.error.is_some());
        app.folder_browser_action(crate::folder_browser::Action::Close);
        assert_eq!(names(&app), ["top.sv"]);
        pick(&mut app, false);
        submit(&mut app, &other);
        assert!(!app.change_dir_active);
        ready(&mut app);
        // The open file stays available next to the chosen sources.
        assert_eq!(names(&app), ["ignore.sv", "other.sv", "top.sv"]);
        assert!(!app.custom_sidebar.scope.as_ref().unwrap().contains(&top));
        pick(&mut app, true);
        submit(&mut app, &top);
        assert!(app.change_dir_active && app.folder_browser.error.is_some());
        submit(&mut app, &lists.join("only.f"));
        ready(&mut app);
        assert_eq!(names(&app), ["other.sv", "top.sv"]);
        assert_eq!(app.custom_sidebar.scope.as_ref().unwrap().count, 2);
        pick(&mut app, true);
        submit(&mut app, &lists.join("bad.f"));
        ready(&mut app);
        assert!(app.custom_sidebar.scope.as_ref().unwrap().warning.is_some());
        assert_eq!(names(&app), ["other.sv", "top.sv"]);
        pick(&mut app, false);
        submit(&mut app, &design);
        ready(&mut app);
        assert_eq!(names(&app), ["top.sv"]);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(
            app.editor().unwrap().file_path.as_deref(),
            Some(top.as_path())
        );
        assert_eq!(app.explorer.root, root);

        // Select a list from a different editor, then follow it to a member
        // that already had a saved folder. The new list must stay selected.
        let pair = lists.join("pair.f");
        std::fs::write(&pair, "../core/top.sv\n../another design/other.sv\n").unwrap();
        pick(&mut app, false);
        submit(&mut app, &other);
        ready(&mut app);
        let mut ed = Editor::test_with_text("module other; endmodule");
        let path = other.join("other.sv");
        ed.file_path = Some(path.clone());
        app.lsp_manager
            .sync_document(&path, ed.content_version, ed.rope.clone());
        app.tabs.push(Tab::new_file(ed));
        app.active_tab = 1;
        app.poll_custom_sidebar();
        ready(&mut app);
        pick(&mut app, true);
        submit(&mut app, &pair);
        ready(&mut app);
        assert_eq!(names(&app), ["other.sv", "top.sv"]);
        app.active_tab = 0;
        app.poll_custom_sidebar();
        ready(&mut app);
        assert_eq!(
            app.custom_sidebar.scope.as_ref().unwrap().active.path(),
            pair
        );
        assert_eq!(names(&app), ["other.sv", "top.sv"]);
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR and the CPS example designs"]
    fn rtl_project_port_hints() {
        let root = std::env::var_os("VTCODE_CPS_WORKSPACE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scratch"));
        let design = |name: &str| {
            if root.join("cps_build").is_dir() {
                root.join("cps_build").join(name).join("rtl").join(name)
            } else {
                root.join(name)
            }
        };
        let nr = design("nr_vdsp");
        let base = design("basecore_RV");
        let top = nr.join("TOP_nr_vdsp.sv");
        let other = base.join("TOP_basecore_RV.sv");
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        assert_eq!(found.len(), 1, "{notices:?}");
        let mut app = App::test_new();
        app.explorer.root = root.clone();
        app.extension_manager.sync_discovered(found, notices);
        app.refresh_language_servers(false);
        let start = Instant::now();
        let text = std::fs::read_to_string(&top).unwrap();
        // Keep a different Decoder open with an unsaved width. Neither the
        // order of pending opens nor the last edited tab should pick a design.
        let child = base.join("control/Decoder.sv");
        let edited = std::fs::read_to_string(&child)
            .unwrap()
            .replace("[31:0] core_instr_i", "[15:0] core_instr_i");
        let base_text = std::fs::read_to_string(&other).unwrap();
        for (path, source) in [(&top, &text), (&other, &base_text), (&child, &edited)] {
            app.lsp_manager.sync_document_owned(path, 1, source.clone());
        }
        wait(&mut app, |a| {
            a.lsp_manager.clients.iter().any(|c| c.initialized)
        });
        let hints = |app: &mut App, path: &std::path::Path, start: usize, end: usize| {
            app.lsp_manager.inlay_hints_dirty = false;
            assert!(
                app.lsp_manager
                    .request_inlay_hints(path, start as u32, end as u32)
            );
            wait(app, |a| a.lsp_manager.inlay_hints_dirty);
            app.lsp_manager
                .inlay_hints
                .iter()
                .map(|hint| {
                    let lsp_types::InlayHintLabel::String(label) = &hint.label else {
                        panic!()
                    };
                    (hint.position.line as usize + 1, label.clone())
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let ports = hints(&mut app, &top, 1775, 1810);
        assert_eq!(
            app.lsp_manager.wasm_scopes["rtl"].active,
            crate::lsp::wasm::Choice::Folder(nr.clone())
        );
        println!("nr_vdsp ready after {:?}: {ports:?}", start.elapsed());
        assert_eq!(ports.len(), 15, "{ports:?}");
        assert_eq!(ports[&1783], "→ in · 21b");
        assert_eq!(ports[&1800], "← out · 1b");
        assert_eq!(ports[&1808], "← out · 32b");
        let decoder = hints(&mut app, &top, 1032, 1066);
        println!("Decoder: {decoder:?}");
        assert_eq!(decoder.len(), 32);
        assert_eq!(decoder[&1036], "→ in · 192b");
        assert_eq!(decoder[&1040], "→ in · 1b");
        assert_eq!(decoder[&1063], "← out · 348b");
        assert!(decoder.values().all(|label| !label.contains(" vs ")));
        let line = base_text
            .lines()
            .position(|l| l.contains(".core_instr_i("))
            .unwrap();
        let sibling = hints(&mut app, &other, line, line + 1);
        assert_eq!(sibling[&(line + 1)], "→ in · 16b vs 32b");
        assert_eq!(hints(&mut app, &top, 1032, 1066), decoder);
        assert!(app.lsp_manager.request_definition(&top, 1032, 5));
        wait(&mut app, |a| !a.lsp_manager.definition_locations.is_empty());
        assert_eq!(
            app.lsp_manager.definition_locations[0]
                .uri
                .to_file_path()
                .unwrap(),
            nr.join("control/Decoder.sv")
        );
    }

    #[test]
    #[ignore = "requires VTCODE_RTL_DIR and scratch/nr_vdsp"]
    fn rtl_sidebar_wasm_memory() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scratch/nr_vdsp");
        let path = root.join("module/Module_DataMemory.sv");
        let text = std::fs::read_to_string(&path).unwrap();
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        let mut app = App::test_new();
        app.explorer.root = root;
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        assert!(app.has_custom_views(), "{notices:?}");
        let mut ed = Editor::test_with_text(&text);
        ed.file_path = Some(path.clone());
        ed.set_cursor(
            152,
            text.lines().nth(152).unwrap().find("P0Offset").unwrap(),
        );
        app.lsp_manager
            .sync_document(&path, ed.content_version, ed.rope.clone());
        app.tabs = vec![Tab::new_file(ed)];
        app.active_tab = 0;
        app.explorer_area = Some(Rect::new(0, 0, 46, 22));
        app.open_custom_views();
        wait(&mut app, |a| {
            !a.custom_sidebar.inspect.is_empty()
                && !a.custom_sidebar.outline.is_empty()
                && a.custom_sidebar.requests == [None; 2]
        });
        capture(&mut app, "memory");
        let before = (app.custom_sidebar.selected, app.custom_sidebar.scroll);
        for ch in "signals 7b offset".chars() {
            key(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        let s = &app.custom_sidebar;
        assert!(s.matches > 0 && s.visible.iter().any(|&i| s.row(i).label == "P0Offset"));
        capture(&mut app, "memory-filter");
        key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(
            (app.custom_sidebar.selected, app.custom_sidebar.scroll),
            before
        );
        for (width, height) in [(26, 18), (61, 28)] {
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            app.colors = crate::app_theme::EditorTheme::Dark.colors();
            term.draw(|f| draw(f, &mut app, f.area())).unwrap();
            let buf = term.backend().buffer();
            let first = app.custom_sidebar.first_row() as u16;
            let line = |y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>();
            let source = line(first - 2);
            assert!(
                source.contains("▸ Files")
                    && source.contains("Folder")
                    && source.contains("module")
                    && source.contains('⋯'),
                "{source}"
            );
            let focus_line = line(first + 1);
            assert!(
                focus_line.contains("P0Offset") && focus_line.contains("7 bits"),
                "{focus_line}"
            );
            if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                dump(
                    &format!("memory{width}"),
                    "dark-plus",
                    term.backend().buffer(),
                );
            }
        }
        let s = &app.custom_sidebar;
        let shortcut = s
            .visible
            .iter()
            .position(|&i| s.row(i).open_view.as_deref() == Some("trace"))
            .unwrap();
        assert_eq!(s.row(s.visible[shortcut]).label, "2 writes · 1 read");
        let y = (s.first_row() + shortcut - s.scroll) as u16;
        app.mouse_col = 8;
        app.mouse_row = y;
        capture(&mut app, "memory-shortcut");
        click(&mut app, 8, y);
        settle(&mut app);
        let s = &app.custom_sidebar;
        assert_eq!(s.views[s.current].id, "trace");
        assert_eq!(app.editor().unwrap().cursor_line, 152);
        assert!(app.active_pane == ActivePane::Explorer);
        app.mouse_row = 0;
        for id in ["graph", "flow", "trace"] {
            click_view(&mut app, id);
            settle(&mut app);
            capture(&mut app, &format!("memory-{id}"));
            assert_eq!(app.editor().unwrap().cursor_line, 152);
        }
        let s = &app.custom_sidebar;
        let pos = s
            .visible
            .iter()
            .position(|&i| {
                s.row(i)
                    .location
                    .as_ref()
                    .is_some_and(|loc| loc.range.start.line == 412)
            })
            .unwrap();
        let y = (pos + s.first_row() - s.scroll) as u16;
        app.mouse_col = 8;
        app.mouse_row = y;
        capture(&mut app, "memory-open");
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(46, 22)).unwrap();
        term.draw(|f| draw(f, &mut app, f.area())).unwrap();
        let peek = |term: &ratatui::Terminal<ratatui::backend::TestBackend>| {
            (0..45)
                .map(|x| term.backend().buffer()[(x, 20)].symbol())
                .collect::<String>()
        };
        assert!(peek(&term).contains("assign p0_offset_r = P0Offset;"));
        key(&mut app, KeyCode::Home, KeyModifiers::NONE);
        term.draw(|f| draw(f, &mut app, f.area())).unwrap();
        assert!(peek(&term).contains("logic [6:0] P0Offset;"));
        click(&mut app, 8, y);
        assert_eq!(app.editor().unwrap().cursor_line, 412);
        assert!(app.active_pane == ActivePane::Editor);
        assert_eq!(app.custom_sidebar.trail.depth(), 0);
        // A graph name uses the same primary source gesture. The graph stays
        // put until explicitly unpinned even though the editor has moved.
        click_view(&mut app, "graph");
        settle(&mut app);
        let s = &app.custom_sidebar;
        let (pos, destination) = s
            .visible
            .iter()
            .enumerate()
            .find_map(|(pos, &i)| {
                let r = s.row(i);
                let line = r.location.as_ref()?.range.start.line as usize;
                (matches!(r.navigation, Some(Navigation::Push(_))) && line != 412)
                    .then_some((pos, line))
            })
            .unwrap();
        let y = (pos + s.first_row() - s.scroll) as u16;
        click(&mut app, 8, y);
        assert!(app.custom_sidebar.pinned);
        assert_eq!(app.editor().unwrap().cursor_line, destination);
        assert_eq!(app.custom_sidebar.trail.depth(), 0);
        click(&mut app, 42, 0);
        assert!(!app.custom_sidebar.pinned);
        settle(&mut app);
    }

    // Runs the separately built extension via real activation, Wasmtime and LSP.
    #[test]
    #[ignore = "set VTCODE_RTL_DIR to the built extension and put CPS designs in scratch"]
    fn rtl_cps_wasm() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scratch");
        let dir = PathBuf::from(std::env::var_os("VTCODE_RTL_DIR").unwrap());
        let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
        assert_eq!(found.len(), 1, "{notices:?}");
        let mut app = App::test_new();
        app.explorer.root = root.clone();
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        app.refresh_language_servers(false);
        assert!(app.has_custom_views(), "{notices:?}");
        assert_eq!(app.lsp_manager.wasm_servers.len(), 1);
        let start = Instant::now();
        for design in ["basecore_RV", "multiwidth_vliw_RV_gen3", "nr_vdsp"] {
            let path = root.join(design).join(format!("TOP_{design}.sv"));
            let source = std::fs::read_to_string(&path).unwrap();
            let line = source
                .lines()
                .position(|s| s.contains("Decoder inst_Decoder("))
                .unwrap();
            let mut editor = Editor::test_with_text(&source);
            editor.file_path = Some(path.clone());
            editor.set_cursor(line, 5);
            app.tabs = vec![Tab::new_file(editor)];
            app.active_tab = 0;
            let ed = &app.tabs[0].editor;
            app.lsp_manager
                .sync_document(&path, ed.content_version, ed.rope.clone());
            app.open_custom_views();
            wait(&mut app, |a| {
                !a.custom_sidebar.outline.is_empty() && !a.custom_sidebar.inspect.is_empty()
            });
            println!("{design} ready after {:?}", start.elapsed());
            let expected = root.join(design).join("control/Decoder.sv");
            for (row, col) in [(line, 5), (line + 1, 9)] {
                assert!(app.lsp_manager.request_definition(&path, row as u32, col));
                wait(&mut app, |a| !a.lsp_manager.definition_locations.is_empty());
                let loc = &app.lsp_manager.definition_locations[0];
                assert_eq!(loc.uri.to_file_path().unwrap(), expected);
                assert_eq!(loc.range.start.line, if row == line { 2 } else { 3 });
            }
            assert!(app.lsp_manager.request_hover(&path, (line + 1) as u32, 9));
            wait(&mut app, |a| a.lsp_manager.hover_content.is_some());
            assert!(
                app.lsp_manager
                    .hover_content
                    .as_ref()
                    .unwrap()
                    .contains("clock")
            );
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(38, 22)).unwrap();
            term.draw(|f| draw(f, &mut app, f.area())).unwrap();
            let buffer = term.backend().buffer();
            let screen = (0..22)
                .map(|y| (0..38).map(|x| buffer[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            println!("{screen}");
            assert!(screen.contains("RTL") && screen.contains("Decoder"));
            assert!(!app.lsp_manager.hover_rows.is_empty());
            if design == "basecore_RV" {
                assert!(app.lsp_manager.request_semantic_tokens_full(&path));
                wait(&mut app, |a| {
                    a.lsp_manager.semantic_tokens_response.is_some()
                });
                let tokens = app.lsp_manager.semantic_tokens_response.take().unwrap();
                println!("Semantic tokens: {}", tokens.data.len());
                assert!(tokens.data.len() > 100);
                assert!(
                    app.lsp_manager
                        .request_completion(&path, (line + 1) as u32, 9, "cl")
                );
                wait(&mut app, |a| a.lsp_manager.completion_response_ready);
                assert!(
                    app.lsp_manager
                        .completion_items
                        .iter()
                        .any(|i| i.label == "clock")
                );
                assert!(app.lsp_manager.request_folding_range(&path));
                wait(&mut app, |a| a.lsp_manager.folding_ranges_dirty);
                assert!(!app.lsp_manager.folding_ranges.is_empty());
                assert!(app.lsp_manager.request_inlay_hints(
                    &path,
                    line as u32,
                    (line + 24) as u32
                ));
                wait(&mut app, |a| a.lsp_manager.inlay_hints_dirty);
                app.lsp_inlay_hints = app
                    .lsp_manager
                    .inlay_hints
                    .iter()
                    .filter_map(|hint| {
                        let lsp_types::InlayHintLabel::String(label) = &hint.label else {
                            return None;
                        };
                        Some(crate::app::InlayHintDisplay::new(
                            hint.position.line,
                            hint.position.character,
                            label.clone(),
                            hint.kind,
                        ))
                    })
                    .collect();
                assert!(app.lsp_inlay_hints.iter().any(|h| h.label.contains("42b")));
                app.explorer_area = Some(Rect::new(0, 0, 38, 22));
                let s = &app.custom_sidebar;
                let definition = s
                    .visible
                    .iter()
                    .position(|&i| s.row(i).label == "Decoder" && s.row(i).location.is_some())
                    .unwrap();
                let y = (s.first_row() + definition - s.scroll) as u16;
                crate::mouse_selection::handle_right_button_down(&mut app, 4, y);
                assert!(app.context_menu_active);
                assert!(
                    app.context_menu_items
                        .iter()
                        .any(|i| i.label == "Copy instance template")
                );
                crate::input_pickers::handle_context_menu_key(&mut app, KeyCode::Esc);
                for id in [
                    "trace",
                    "flow",
                    "bits",
                    "clocks",
                    "hierarchy",
                    "checks",
                    "design",
                ] {
                    if id == "flow" {
                        // Hit-test a real port binding in the rendered source.
                        let (signal_line, binding) = source
                            .lines()
                            .enumerate()
                            .find(|(_, s)| s.contains(".cps_actions_o(cps_actions)"))
                            .unwrap();
                        let signal_col = binding.rfind("cps_actions").unwrap();
                        app.lsp_semantic_tokens = crate::lsp::decode_semantic_tokens(&tokens.data);
                        app.lsp_semantic_target =
                            crate::lsp::SemanticTokenTarget::new(app.editor().unwrap(), 0);
                        app.show_minimap = false;
                        app.sticky_scroll = false;
                        app.show_inlay_hints = true;
                        app.show_semantic_tokens = true;
                        app.active_pane = ActivePane::Editor;
                        app.tabs[0].editor.word_wrap = false;
                        app.tabs[0].editor.scroll_offset = line - 2;
                        let mut editor_term =
                            ratatui::Terminal::new(ratatui::backend::TestBackend::new(136, 32))
                                .unwrap();
                        let paint = |app: &mut App, f: &mut Frame| {
                            draw(f, app, Rect::new(0, 0, 38, 32));
                            crate::ui_editor::draw_editor(f, app, Rect::new(38, 0, 98, 32));
                            if app.context_menu_active {
                                crate::ui_dialogs::draw_context_menu(f, app);
                            }
                        };
                        editor_term.draw(|f| paint(&mut app, f)).unwrap();
                        let area = app.code_area.unwrap();
                        crate::mouse_selection::handle_right_button_down(
                            &mut app,
                            area.x + signal_col as u16,
                            area.y + (signal_line - line + 2) as u16,
                        );
                        assert_eq!(app.editor().unwrap().cursor_line, signal_line);
                        assert!(app.context_menu_active);
                        app.context_menu_selected = app
                            .context_menu_items
                            .iter()
                            .position(|i| i.label == "Show drivers and loads")
                            .unwrap();
                        editor_term.draw(|f| paint(&mut app, f)).unwrap();
                        assert!(app.context_menu_inner.is_some());
                        if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                            dump("editor", "dark-plus", editor_term.backend().buffer());
                        }
                        crate::input_pickers::handle_context_menu_key(&mut app, KeyCode::Enter);
                    } else if id == "bits" {
                        // A constant select can lead through a named binding into the decoder.
                        let (row, equation) = source
                            .lines()
                            .enumerate()
                            .find(|(_, s)| s.contains("cps_actions[3]"))
                            .unwrap();
                        let bit = equation.find("cps_actions[3]").unwrap() + "cps_actions[".len();
                        app.tabs[0].editor.set_cursor(row, bit);
                        assert!(app.lsp_manager.request_hover(&path, row as u32, bit as u32));
                        wait(&mut app, |a| a.lsp_manager.hover_content.is_some());
                        assert!(
                            app.lsp_manager
                                .hover_content
                                .as_ref()
                                .unwrap()
                                .contains("andi@stage2")
                        );
                        assert!(
                            app.lsp_manager
                                .request_definition(&path, row as u32, bit as u32)
                        );
                        wait(&mut app, |a| !a.lsp_manager.definition_locations.is_empty());
                        let loc = &app.lsp_manager.definition_locations[0];
                        assert_eq!(loc.uri.to_file_path().unwrap(), expected);
                        assert!(
                            std::fs::read_to_string(&expected)
                                .unwrap()
                                .lines()
                                .nth(loc.range.start.line as usize)
                                .unwrap()
                                .contains("assign cps_actions_o[3]")
                        );
                    } else {
                        app.tabs[0].editor.set_cursor(line, 5);
                        click_view(&mut app, id);
                    }
                    wait(&mut app, |a| a.custom_sidebar.requests == [None; 2]);
                    let state = &app.custom_sidebar;
                    assert_eq!(
                        state.views[state.current].id,
                        if id == "bits" { "flow" } else { id }
                    );
                    assert!(!state.visible.is_empty());
                    if id == "bits" {
                        assert!(
                            state
                                .inspect
                                .iter()
                                .any(|r| r.label.contains("cps_actions[3]"))
                        );
                    }
                    if id == "clocks" {
                        assert!(state.outline.iter().any(|r| r.label.contains("Decoder")));
                    }
                    if id == "flow" {
                        assert!(state.inspect.iter().any(|r| r.label == "fu_alu1_arg1"));
                        assert!(
                            state
                                .inspect
                                .iter()
                                .any(|r| r.label.contains("Decoder.cps_actions_o"))
                        );
                    }
                    if id == "trace" {
                        let binding = state
                            .visible
                            .iter()
                            .position(|&i| state.row(i).label == "cps_dpmng_stage_hold_mask_i")
                            .unwrap();
                        app.mouse_row = (state.first_row() + binding - state.scroll) as u16;
                        app.mouse_col = 8;
                    }
                    term.draw(|f| draw(f, &mut app, f.area())).unwrap();
                    if id == "trace" {
                        let preview = |y: u16| {
                            (0..37)
                                .map(|x| term.backend().buffer()[(x, y)].symbol())
                                .collect::<String>()
                        };
                        assert!(preview(19).contains(".cps_dpmng_stage_hold_mask_i("));
                        assert!(preview(20).contains("cps_dpmng_stage_hold_mask),"));
                    }
                    if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                        let saved = app.colors;
                        for theme in [
                            crate::app_theme::EditorTheme::Dark,
                            crate::app_theme::EditorTheme::Light,
                        ] {
                            app.colors = theme.colors();
                            term.draw(|f| draw(f, &mut app, f.area())).unwrap();
                            dump(id, theme.syntax_theme_key(), term.backend().buffer());
                        }
                        app.colors = saved;
                    }
                    if id == "trace" {
                        app.mouse_row = 0;
                        app.mouse_col = 0;
                    }
                    let buffer = term.backend().buffer();
                    println!(
                        "{}",
                        (0..22)
                            .map(|y| (0..38).map(|x| buffer[(x, y)].symbol()).collect::<String>())
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                }
            }
            let start = Instant::now();
            for _ in 0..100 {
                assert!(app.lsp_manager.request_hover(&path, (line + 1) as u32, 9));
                while app.lsp_manager.hover_content.is_none() {
                    app.lsp_manager.poll();
                    assert!(start.elapsed() < Duration::from_secs(10));
                    std::thread::yield_now();
                }
            }
            println!("100 warm hover round trips: {:?}", start.elapsed());
            assert!(!app.poll_custom_sidebar());
            // Exercise each complete bus, including the 348-bit vector in nr_vdsp.
            let (decl, text) = source
                .lines()
                .enumerate()
                .find(|(_, s)| s.trim_end().ends_with(" cps_actions;"))
                .unwrap();
            let width = text
                .split_once('[')
                .unwrap()
                .1
                .split_once(':')
                .unwrap()
                .0
                .parse::<usize>()
                .unwrap()
                + 1;
            let col = text.find("cps_actions").unwrap();
            let idx = app.lsp_manager.document_feedback_client(&path).unwrap();
            let uri = lsp_types::Url::from_file_path(&path).unwrap();
            let begin = Instant::now();
            let id=app.lsp_manager.clients[idx].send_request("vtcode/inspect",Some(json!({
                "view":"flow","textDocument":{"uri":uri},"position":{"line":decl,"character":col}
            }))).unwrap();
            let rows = loop {
                app.lsp_manager.poll();
                if let Some((received, items)) =
                    app.lsp_manager.sidebar_replies.remove("vtcode/inspect")
                    && received == id
                {
                    break items;
                }
                assert!(
                    begin.elapsed() < Duration::from_secs(10),
                    "{design} {:?}",
                    app.lsp_manager.startup_errors
                );
                std::thread::yield_now();
            };
            let header = rows
                .iter()
                .position(|r| r.label == "Bit assignments")
                .unwrap();
            assert_eq!(rows[header].detail, width.to_string());
            for bit in 0..width {
                assert!(
                    rows[header + 1 + bit]
                        .label
                        .starts_with(&format!("[{bit}] ")),
                    "{design} bit {bit}"
                );
            }
            println!(
                "{design} bus Flow: {width} bit assignments in {:?}",
                begin.elapsed()
            );
            let requests = app.custom_sidebar.requests;
            app.tabs[0].editor.set_cursor(line + 1, 9);
            app.poll_custom_sidebar();
            assert_eq!(app.custom_sidebar.requests[0], requests[0]);
            assert_ne!(app.custom_sidebar.requests[1], requests[1]);
            wait(&mut app, |a| a.custom_sidebar.requests[1].is_none());
        }
        let path = root.join("nr_vdsp/control/Decoder.sv");
        let mut text = ropey::Rope::from_str(&std::fs::read_to_string(&path).unwrap());
        app.lsp_manager.sync_document(&path, 1, text.clone());
        let semantic = Instant::now();
        assert!(app.lsp_manager.request_semantic_tokens_full(&path));
        wait(&mut app, |a| {
            a.lsp_manager.semantic_tokens_response.is_some()
        });
        let tokens = app.lsp_manager.semantic_tokens_response.take().unwrap();
        println!(
            "Large decoder semantic tokens: {} after {:?}",
            tokens.data.len(),
            semantic.elapsed()
        );
        assert!(tokens.data.len() > 1000);
        let client = app.lsp_manager.document_feedback_client(&path).unwrap();
        let uri = lsp_types::Url::from_file_path(&path).unwrap();
        for _ in 0..2 {
            let start = Instant::now();
            let id=app.lsp_manager.clients[client].send_request("vtcode/inspect",Some(json!({
                "view":"flow","textDocument":{"uri":uri},"position":{"line":5,"character":26}
            }))).unwrap();
            loop {
                app.lsp_manager.poll();
                assert!(
                    app.lsp_manager.startup_errors.is_empty(),
                    "{:?}",
                    app.lsp_manager.startup_errors
                );
                if let Some((request, rows)) =
                    app.lsp_manager.sidebar_replies.remove("vtcode/inspect")
                    && request == id
                {
                    assert!(rows.iter().any(|r| r.label == "core_instr_i"));
                    println!(
                        "Large decoder Flow: {} rows in {:?}",
                        rows.len(),
                        start.elapsed()
                    );
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::yield_now();
            }
        }
        assert!(app.lsp_manager.request_hover(&path, 5, 26));
        wait(&mut app, |a| a.lsp_manager.hover_content.is_some());
        assert!(
            app.lsp_manager
                .hover_content
                .as_ref()
                .unwrap()
                .contains("191:0")
        );
        let start = Instant::now();
        let byte = text.to_string().find("191:0").unwrap();
        let at = text.byte_to_char(byte);
        text.remove(at..at + 3);
        text.insert(at, "127");
        app.lsp_manager.sync_document(&path, 2, text.clone());
        assert!(app.lsp_manager.request_hover(&path, 5, 26));
        wait(&mut app, |a| a.lsp_manager.hover_content.is_some());
        assert!(
            app.lsp_manager
                .hover_content
                .as_ref()
                .unwrap()
                .contains("127:0")
        );
        println!("Edit to hover in 1.94 MB decoder: {:?}", start.elapsed());
        let start = Instant::now();
        text.insert(0, "// Unsaved heading\n");
        app.lsp_manager.sync_document(&path, 3, text);
        assert!(app.lsp_manager.request_hover(&path, 6, 26));
        wait(&mut app, |a| a.lsp_manager.hover_content.is_some());
        assert!(
            app.lsp_manager
                .hover_content
                .as_ref()
                .unwrap()
                .contains("Decoder.sv:7")
        );
        println!(
            "Structural edit to hover in 1.94 MB decoder: {:?}",
            start.elapsed()
        );
        assert!(app.lsp_manager.request_workspace_symbol("core_instr_i"));
        wait(&mut app, |a| a.lsp_manager.workspace_symbols_dirty);
        assert!(
            app.lsp_manager
                .workspace_symbols
                .iter()
                .any(|sym| sym.name == "core_instr_i"
                    && sym.location.uri.to_file_path().unwrap() == path)
        );
        // A fresh workspace also exercises links, watcher deltas and a real
        // Ctrl+click through the editor, without changing any CPS sources.
        let temp = tempfile::tempdir().unwrap();
        let header = temp.path().join("config.vh");
        let parent = temp.path().join("parent.v");
        let code = "`include \"config.vh\"\nmodule parent; child inst(); endmodule\n";
        std::fs::write(&parent, code).unwrap();
        std::fs::write(&header, "`define COUNT 42").unwrap();
        let mut editor = Editor::test_with_text(code);
        editor.file_path = Some(parent.clone());
        editor.content_version = 1;
        app.tabs = vec![Tab::new_file(editor)];
        app.active_tab = 0;
        app.explorer.root = temp.path().into();
        app.refresh_language_servers(true);
        app.lsp_manager.sync_document_owned(&parent, 1, code.into());
        wait(&mut app, |a| {
            a.lsp_manager.document_feedback_client(&parent).is_some()
        });
        assert!(app.lsp_manager.request_document_links(&parent));
        wait(&mut app, |a| a.lsp_manager.document_links_dirty);
        assert_eq!(
            app.lsp_manager.document_links[0]
                .target
                .as_ref()
                .unwrap()
                .to_file_path()
                .unwrap(),
            header
        );
        let child = temp.path().join("child.v");
        std::fs::write(&child, "// Child\nmodule child; endmodule\n").unwrap();
        assert!(app.lsp_manager.refresh_wasm_sources(
            &[crate::background::WorkspacePathChange {
                path: child.clone(),
                is_dir: false,
                exists: true,
                modified: None,
                len: None,
                observed_at: Instant::now()
            }],
            false
        ));
        // This draw uses the full terminal for the editor.
        app.explorer_area = None;
        app.active_pane = ActivePane::Editor;
        app.terminal_has_focus = true;
        app.show_line_numbers = false;
        app.show_minimap = false;
        app.sticky_scroll = false;
        app.show_inlay_hints = false;
        app.show_semantic_tokens = false;
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 10)).unwrap();
        term.draw(|f| crate::ui_editor::draw_editor(f, &mut app, f.area()))
            .unwrap();
        let area = app.code_area.unwrap();
        crate::mouse::handle_mouse(
            &mut app,
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                modifiers: KeyModifiers::CONTROL,
                column: area.x + 16,
                row: area.y + 1,
            },
        );
        assert!(app.lsp_goto_pending);
        wait(&mut app, |a| a.lsp_manager.definition_dirty);
        crate::app_lsp_poll::poll_lsp(&mut app, &mut false);
        assert_eq!(app.editor().unwrap().file_path.as_ref(), Some(&child));
        app.wait_for_background(Duration::from_secs(5), |app| {
            !app.editor().unwrap().bg_loading
        });
        assert_eq!(app.editor().unwrap().cursor_line, 1);
        app.extension_manager.records[0].user_unloaded = true;
        app.refresh_custom_views();
        app.refresh_language_servers(false);
        assert!(!app.has_custom_views());
        assert!(app.lsp_manager.clients.is_empty());
    }
}
