pub(crate) mod menu;
mod navigation;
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
            row.depth = row.depth.min(6);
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
    language: Option<String>,
    inspect: bool,
}

#[derive(Default)]
pub(crate) struct State {
    menu: menu::Menu,
    trail: Trail,
    views: Vec<View>,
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
    visible: Vec<usize>,
    selected: usize,
    scroll: usize,
    height: usize,
}

impl State {
    pub(crate) fn invalidate(&mut self) {
        self.pinned = false;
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
        if self.document.is_some() && self.requests == [None; 2] {
            self.pinned = !self.pinned;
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

    fn rebuild(&mut self) {
        self.visible.clear();
        self.matches = 0;
        let needle = self.filter.to_lowercase();
        let mut hidden = false;
        let mut heading = None;
        let mut parents = Vec::with_capacity(6);
        for (index, row) in self.inspect.iter().chain(&self.outline).enumerate() {
            if index == self.inspect.len() {
                hidden = false;
                heading = None;
                parents.clear();
            }
            parents.truncate(usize::from(row.depth));
            if row.kind == "section" {
                hidden = self.is_folded(row);
                if needle.is_empty() {
                    self.visible.push(index);
                } else {
                    heading = Some(index);
                }
            } else if !hidden
                && (needle.is_empty()
                    || row.label.to_lowercase().contains(&needle)
                    || row.detail.to_lowercase().contains(&needle))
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
                self.visible.push(index);
            }
            if !needle.is_empty() && row.branch.is_some() {
                parents.push(index);
            }
        }
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
        self.scroll_by(0);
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
        if current == self.current {
            return;
        }
        self.saved.insert(
            self.current,
            (
                std::mem::take(&mut self.filter),
                std::mem::take(&mut self.folded),
            ),
        );
        self.current = current;
        (self.filter, self.folded) = self.saved.remove(&current).unwrap_or_default();
        self.invalidate();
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
    pub(crate) fn has_custom_views(&self) -> bool {
        !self.custom_sidebar.views.is_empty()
    }

    pub(crate) fn custom_view_title(&self) -> String {
        self.custom_sidebar
            .views
            .get(self.custom_sidebar.current)
            .map_or_else(|| "Extension Views".into(), |v| v.title.clone())
    }

    pub(crate) fn refresh_custom_views(&mut self) {
        let mut views = Vec::new();
        for record in &self.extension_manager.records {
            if record.state != crate::extensions::ExtensionState::Loaded
                || record.user_unloaded
                || !record.manifest.enabled
            {
                continue;
            }
            for view in &record.manifest.sidebar_views {
                views.push(View {
                    owner: record.manifest.id.clone(),
                    id: view.id.clone(),
                    title: view.title.clone(),
                    inspect: view.inspect,
                    language: record
                        .manifest
                        .language_server
                        .as_ref()
                        .map(|s| s.language.clone()),
                });
            }
        }
        if self.custom_sidebar.views != views {
            self.custom_sidebar = State {
                views,
                ..Default::default()
            };
        }
        if !self.has_custom_views() && self.sidebar_view == SidebarView::Custom {
            self.sidebar_view = SidebarView::Explorer;
            self.sync_activity_bar_selection();
        }
    }

    pub(crate) fn open_custom_views(&mut self) {
        if !self.has_custom_views() {
            return;
        }
        self.sidebar_view = SidebarView::Custom;
        self.global_search_active = false;
        self.active_pane = ActivePane::Explorer;
        self.reveal_sidebar();
        self.sync_activity_bar_selection();
        self.poll_custom_sidebar();
    }

    pub(crate) fn poll_custom_sidebar(&mut self) -> bool {
        if self.sidebar_view != SidebarView::Custom || !self.sidebar_is_visible() || self.zen_mode {
            return false;
        }
        let state = &mut self.custom_sidebar;
        let Some(view) = state.views.get(state.current) else {
            return false;
        };
        let Some(language) = &view.language else {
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
        let cursor = (editor.cursor_line, editor.cursor_col);
        let changed = state.document != Some(doc);
        let mut redraw = navigating;
        if changed || (view.inspect && state.cursor != Some(cursor)) {
            let Ok(uri) = lsp_types::Url::from_file_path(path) else {
                return false;
            };
            let params = json!({"view":view.id, "textDocument":{"uri":uri},
                "position":{"line": cursor.0,"character":crate::lsp_positions::to_utf16(&editor.rope,cursor.0,cursor.1)}});
            let client = &mut manager.clients[idx];
            if changed {
                if state.document.is_none_or(|(id, _)| id != doc.0) {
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
                state.status = "Loading outline…".into();
                redraw = true;
            }
            if view.inspect {
                state.trail = Trail::anchor(idx, &params);
                state.requests[1] = client.send_request("vtcode/inspect", Some(params)).ok();
                state.cursor = state.requests[1].map(|_| cursor);
            }
        }
        redraw |= state.receive(
            &mut manager.sidebar_replies,
            self.active_pane == ActivePane::Editor,
        );
        redraw
    }
}

fn activate(app: &mut App) {
    let state = &mut app.custom_sidebar;
    let Some(&idx) = state.visible.get(state.selected) else {
        return;
    };
    let row = state.row(idx);
    if row.kind == "section" {
        state.toggle_section(row.label.clone());
    } else if let Some(nav) = row.navigation.clone()
        && state.can_navigate(idx)
    {
        state.navigate(nav);
    } else if let Some(loc) = row.location.clone() {
        navigation::open_source(app, &loc);
    } else if let Some(id) = row.command.clone() {
        let owner = state.views[state.current].owner.clone();
        app.run_extension_command_with_optional_context(&owner, &id, None);
    }
}

fn jump(app: &mut App, loc: &lsp_types::Location) -> bool {
    let Ok(path) = loc.uri.to_file_path() else {
        return false;
    };
    let current = app
        .editor()
        .is_some_and(|ed| ed.file_path.as_ref() == Some(&path));
    if !current
        && (app.remote_workspace.is_some()
            || !app.explorer.root.is_absolute()
            || !path.starts_with(&app.explorer.root))
    {
        return false;
    }
    app.push_nav_history();
    app.open_file(&path);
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
    match code {
        KeyCode::Tab | KeyCode::BackTab => {
            s.next_view(code == KeyCode::BackTab || modifiers.contains(KeyModifiers::SHIFT))
        }
        KeyCode::Esc if s.filter.is_empty() => app.active_pane = ActivePane::Editor,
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
                let y = area.y + 2 + u16::from(s.views.len() > 1) + (s.selected - s.scroll) as u16;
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
        KeyCode::Enter | KeyCode::Right => activate(app),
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
            s.reveal();
        }
        _ => {
            match code {
                KeyCode::Esc => s.filter.clear(),
                KeyCode::Backspace => {
                    s.filter.pop();
                }
                KeyCode::Char(c)
                    if (modifiers - KeyModifiers::SHIFT).is_empty()
                        && !c.is_control()
                        && s.filter.len() < 128 =>
                {
                    s.filter.push(c)
                }
                _ => return,
            }
            s.rebuild();
            s.scroll = 0;
            let needle = s.filter.to_lowercase();
            s.selected = s
                .visible
                .iter()
                .position(|&i| {
                    let r = s.row(i);
                    r.kind != "section"
                        && (needle.is_empty()
                            || r.label.to_lowercase().contains(&needle)
                            || r.detail.to_lowercase().contains(&needle))
                })
                .unwrap_or(0);
            if s.height > 0 {
                s.reveal();
            }
        }
    }
}

// Use the same theme layers in both views. The tooltip composites them
// against the actual popup surface, including translucent hover backgrounds.
fn role(
    kind: &str,
    ui: &crate::theme_workbench::WorkbenchColors,
) -> (&'static str, crate::theme_workbench::ColorLayer) {
    let c = &ui.chart_colors;
    match kind {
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
    let x = usize::from(col.saturating_sub(area.x + u16::from(app.sidebar_right)));
    let y = usize::from(row.saturating_sub(area.y));
    let width = area.width.saturating_sub(1) as usize;
    let filter = 1 + usize::from(s.views.len() > 1);
    if y == 0 {
        if x < 7 && s.trail.depth() > 0 && width >= 18 {
            s.navigate(Navigation::Back(1));
        } else if width >= 18 && x >= width - 8 && s.document.is_some() {
            s.toggle_pin();
        } else {
            s.next_view(false);
        }
    } else if y < filter {
        let hit = tabs(s, width).find(|&(_, l, r)| (l..r).contains(&x));
        if let Some((index, ..)) = hit {
            s.select_view(index);
        }
    } else if y == filter {
        if x >= width.saturating_sub(4) {
            s.filter.clear();
            s.selected = 0;
            s.scroll = 0;
            s.rebuild();
        }
    } else {
        let offset = y - filter - 1;
        if offset < s.height && s.scroll + offset < s.visible.len() {
            s.selected = s.scroll + offset;
            let idx = s.visible[s.selected];
            if s.branch_at(idx).is_some() && x <= usize::from(s.row(idx).depth) * 2 + 3 {
                s.toggle_branch(idx);
            } else {
                activate(app);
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
    let title = app.custom_view_title();
    let focused = app.active_pane == ActivePane::Explorer;
    let state = &mut app.custom_sidebar;
    let multi = state.views.len() > 1;
    let first = 2 + usize::from(multi);
    let expanded_footer = area.height >= 14;
    state.height = (area.height as usize).saturating_sub(first + 1 + usize::from(expanded_footer));
    state.scroll_by(0);
    f.render_widget(Block::default().style(style), area);
    let rect = |n: usize| Rect::new(area.x, area.y + n as u16, area.width, 1);
    let w = area.width as usize;
    let accent = |idx, surface| ui.readable_foreground(ui.chart_color(idx, surface), surface, 4.5);
    let pin = if state.document.is_none() || w < 18 {
        ""
    } else if state.pinned {
        "◆ Pinned"
    } else {
        " ◇ Pin  "
    };
    let prefix = if state.trail.depth() > 0 && w >= 18 {
        " ‹ Back "
    } else {
        " ◈ "
    };
    let head = vec![
        Span::styled(prefix, style.fg(accent(3, bg)).add_modifier(bold)),
        Span::styled(
            clip(&title, w.saturating_sub(1 + prefix.width() + pin.width())),
            style.add_modifier(bold),
        ),
    ];
    f.render_widget(Paragraph::new(Line::from(head)), rect(0));
    if !pin.is_empty() {
        let surface = if state.pinned {
            ui.badge_style(bg)
        } else {
            style.fg(accent(1, bg))
        };
        f.render_widget(
            Paragraph::new(pin).style(surface),
            Rect::new(area.right() - 8, area.y, 8, 1),
        );
    }
    if area.height < 2 {
        return;
    }
    if multi {
        for (i, l, r) in tabs(state, w) {
            let item = &state.views[i];
            let label = item.title.rsplit(" · ").next().unwrap_or(&item.title);
            let target = Rect::new(area.x + l as u16, area.y + 1, (r - l) as u16, 1);
            let over = target.contains((app.mouse_col, app.mouse_row).into());
            let mut tab =
                ui.list_row_style(ui.sidebar_foreground, bg, i == state.current, true, over);
            if i == state.current {
                tab = tab.add_modifier(bold | Modifier::UNDERLINED);
            }
            f.render_widget(
                Paragraph::new(if r - l > label.width() {
                    format!("{label} ")
                } else {
                    clip(label, r - l)
                })
                .centered()
                .style(tab),
                target,
            );
        }
    }
    if (area.height as usize) < first {
        return;
    }
    let input = ui.input_style(bg);
    let input_accent = input.fg(accent(1, input.bg.unwrap_or(bg)));
    let mut field = vec![Span::styled(" ⌕ ", input_accent)];
    if state.filter.is_empty() {
        field.push(Span::styled(
            "Type to filter",
            input.fg(ui.input_placeholder_color(bg)),
        ));
    } else {
        let suffix = if w >= 14 {
            format!(" {}  × ", state.matches)
        } else {
            " × ".into()
        };
        let room = w.saturating_sub(3 + suffix.width());
        let mut query = state.filter.as_str();
        while query.width() > room {
            query = &query[query.chars().next().unwrap().len_utf8()..];
        }
        field.push(Span::raw(query));
        field.push(Span::raw(" ".repeat(room.saturating_sub(query.width()))));
        field.push(Span::styled(suffix, input_accent.add_modifier(bold)));
    }
    let search = Line::from(field);
    f.render_widget(Paragraph::new(search).style(input), rect(first - 1));
    if state.height == 0 {
        return;
    }
    if state.visible.is_empty() {
        let message = if !state.status.is_empty() {
            state.status.as_str()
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
    let total = state.visible.len();
    let thumb = (state.height * state.height / total.max(1)).clamp(1, state.height);
    let top = state.scroll * (state.height - thumb) / total.saturating_sub(state.height).max(1);
    let (track, slider) = ui.scrollbar_colors(bg, false, false);
    for (n, &i) in state
        .visible
        .iter()
        .skip(state.scroll)
        .take(state.height)
        .enumerate()
    {
        let row = state.row(i);
        let selected = state.selected == state.scroll + n && focused;
        let target = rect(n + first);
        let hovered = target.contains((app.mouse_col, app.mouse_row).into());
        let section = row.kind == "section";
        let base = if row.kind == "focus" {
            ui.list_row_style(
                ui.section_foreground,
                ui.bg_section,
                selected,
                focused,
                hovered,
            )
            .add_modifier(bold)
        } else if section {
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
                if state.is_folded(row) { "▸" } else { "▾" },
                child.map_or(ui.chart_colors[1], |c| role(&c.kind, ui).1),
            )
        } else {
            role(&row.kind, ui)
        };
        let preferred = layer.over(surface).unwrap_or(fg);
        let color = legible(preferred, surface, base.fg.unwrap_or(fg));
        let label = if selected || row.kind.is_empty() {
            base
        } else {
            base.fg(color)
        };
        let small = if section {
            ui.badge_style(surface)
        } else {
            base.fg(ui.description_color(surface))
        };
        let hit = base
            .fg(ui.list_match_color(surface, selected))
            .add_modifier(bold | Modifier::UNDERLINED);
        let mut branch = String::new();
        if state.can_navigate(i)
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
            for depth in 0..row.depth {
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
        let budget = w.saturating_sub(4 + branch.width());
        let detail = if section && !row.detail.is_empty() {
            format!(" {} ", row.detail)
        } else {
            row.detail.clone()
        };
        let room = detail.width().min(if section {
            budget / 2
        } else if row.navigation.is_some() {
            budget * 2 / 5
        } else {
            budget / 3
        });
        let meter = row.meter.filter(|_| budget >= 22 && needle.is_empty());
        let bar_width = if meter.is_some() {
            (budget / 3).min(12)
        } else {
            0
        };
        let meter_room = bar_width + usize::from(bar_width > 0);
        let name = filtered_label(
            &row.label,
            budget.saturating_sub(room + usize::from(room > 0) + meter_room),
            &needle,
        );
        let gap = budget.saturating_sub(room + name.width() + meter_room);
        let mut spans = vec![Span::styled(
            format!("{}{branch}{mark} ", if selected { "▏" } else { " " }),
            base.fg(color).add_modifier(bold),
        )];
        matched(&mut spans, name, &needle, label, hit);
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
            filtered_label(&detail, room, &needle),
            &needle,
            small,
            hit,
        );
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

    fn dump(id: &str, theme: &str, buffer: &ratatui::buffer::Buffer) {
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
            let button = crate::ui_chrome::activity_regions(area, pos, true)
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
        key(app, KeyCode::Enter, KeyModifiers::NONE);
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
                click(app, 2, 3 + pos as u16);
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
        click(&mut app, 6, 3 + pos as u16);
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
                crate::mouse_selection::handle_right_button_down(&mut app, 4, 4);
                assert!(app.context_menu_active);
                assert!(
                    app.context_menu_items
                        .iter()
                        .any(|i| i.label == "Copy instance template")
                );
                crate::input_pickers::handle_context_menu_key(&mut app, KeyCode::Esc);
                for (col, id) in [
                    (9, "trace"),
                    (15, "flow"),
                    (15, "bits"),
                    (27, "clocks"),
                    (27, "hierarchy"),
                    (32, "checks"),
                    (4, "design"),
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
                            .position(|i| i.label == "Explore signal flow")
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
                        if id == "design" {
                            click(&mut app, 4, 1);
                        }
                        click(&mut app, col, 1);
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
                    term.draw(|f| draw(f, &mut app, f.area())).unwrap();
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
