//! Compact, keyboard-accessible desk and tab-group controls in the tab strip.
use crate::app::App;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const TAB_BAR_DESK_NAME_WIDTH: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Mode {
    Switch,
    New,
    Rename,
    GroupNew,
    Group(u64),
    AddGroup,
    Move { ids: Vec<u64>, copy: bool },
    Window(WindowItem),
    Close,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WindowItem {
    Tab(u64),
    File(std::path::PathBuf),
}

#[derive(Clone)]
enum Action {
    Switch(u64),
    New,
    Rename,
    Close,
    Create(bool),
    SaveName,
    MakeGroup,
    AddGroup(u64),
    GroupRename(u64),
    Color(u64, u8),
    Collapse(u64),
    Ungroup(u64),
    CloseGroup(u64),
    Move(u64),
    MoveNew,
    MoveGroup(u64),
    Window(Option<crate::tab_windows::WindowId>),
    ConfirmClose,
    Cancel,
}
#[derive(Default)]
pub(crate) struct Popup {
    pub mode: Option<Mode>,
    pub text: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
    pub history: crate::text_input::TextInputHistory,
    pub selected: usize,
    pub scroll: usize,
    pub area: Rect,
    pub input: Rect,
    pub input_map: Option<crate::text_input::TextInputHitMap>,
    pub input_drag: bool,
    pub origin: (u16, u16),
    hits: Vec<(Rect, Action)>,
}

pub(crate) fn open(app: &mut App, mode: Mode) {
    if crate::ui_modal::active(app).is_some() {
        return;
    }
    app.clear_transient_editor_state();
    app.clear_tab_tooltip();
    app.tab_context_active = false;
    app.palette.active = false;
    if mode == Mode::Close && app.current_desk_is_empty() {
        app.close_desk();
        return;
    }
    let text = match mode {
        Mode::Rename => app.current_desk_name().to_owned(),
        Mode::Group(id) => app
            .desks
            .groups
            .get(&id)
            .map_or(String::new(), |g| g.name.clone()),
        _ => String::new(),
    };
    let area = host_area(app).unwrap_or(Rect::new(2, 1, 0, 0));
    app.desks.popup = Popup {
        mode: Some(mode),
        cursor: text.len(),
        anchor: (!text.is_empty()).then_some(0),
        text,
        origin: (area.x, area.bottom()),
        ..Default::default()
    };
}

fn host_area(app: &App) -> Option<Rect> {
    app.groups
        .iter()
        .enumerate()
        .filter(|(i, _)| app.group_in_current_desk(*i))
        .filter_map(|(i, g)| {
            if i == app.active_group {
                app.tab_bar_area
            } else {
                g.tab_bar_area
            }
        })
        .chain(app.tab_bar_area)
        .min_by_key(|r| (r.y, r.x))
}

#[derive(Default)]
pub(crate) struct Controls {
    pub(crate) new_desk: Rect,
    pub(crate) desk_picker: Rect,
    pub(crate) sidebar_toggle: Rect,
    pub(crate) sidebar_auto_hide: Rect,
    pub(crate) width: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarButton {
    Visibility,
    AutoHide,
}

impl Controls {
    pub(crate) fn sidebar_button_at(&self, position: Position) -> Option<SidebarButton> {
        if self.sidebar_toggle.contains(position) {
            Some(SidebarButton::Visibility)
        } else if self.sidebar_auto_hide.contains(position) {
            Some(SidebarButton::AutoHide)
        } else {
            None
        }
    }
}

pub(crate) fn controls(app: &App, area: Rect, group: usize) -> Controls {
    let mut controls = Controls::default();
    if group != app.desks.host || area.is_empty() || app.detached_window_id().is_some() {
        return controls;
    }
    let button_width = if area.width >= 44 { 3 } else { 1 };
    // A sidebar in its own window has nothing to hide or show here.
    let sidebar_buttons = !app.zen_mode && !app.sidebar_undocked();
    let toggle_width = if sidebar_buttons
        && app.activity_bar_position == crate::settings::ActivityBarPosition::Top
    {
        button_width
    } else {
        0
    };
    controls.sidebar_toggle = Rect::new(area.x, area.y, toggle_width, 1);
    let auto_hide_width = if sidebar_buttons {
        button_width.min(area.width - toggle_width)
    } else {
        0
    };
    controls.sidebar_auto_hide =
        Rect::new(controls.sidebar_toggle.right(), area.y, auto_hide_width, 1);
    let sidebar_width = toggle_width + auto_hide_width;
    // Compact sidebar buttons use the separator's cell budget in narrow strips.
    let separator_width = u16::from(auto_hide_width != 1 && toggle_width != 1);
    let available = area.width - sidebar_width;
    let desk_x = controls.sidebar_auto_hide.right();
    if app.desk_count() <= 1 {
        if available >= 3 + separator_width {
            controls.new_desk = Rect::new(desk_x, area.y, 3, 1);
        }
    } else if area.width >= 4 && available >= 2 + separator_width {
        let name_width = app.current_desk_name().width().min(TAB_BAR_DESK_NAME_WIDTH) as u16;
        // Leave room for the separator and 16 cells of file tabs when space allows.
        let width = (name_width + 3).min(available.saturating_sub(16 + separator_width));
        controls.desk_picker = Rect::new(desk_x, area.y, if width < 4 { 2 } else { width }, 1);
    }
    let desk_width = controls.new_desk.width + controls.desk_picker.width;
    controls.width = desk_width + sidebar_width + separator_width * u16::from(desk_width > 0);
    controls
}

pub(crate) fn visible_controls(app: &App) -> Option<Controls> {
    if app.change_dir_active || !app.show_tab_bar {
        return None;
    }
    Some(controls(app, host_area(app)?, app.desks.host))
}

pub(crate) fn group_color(app: &App, color: u8) -> Color {
    let color = match color % 6 {
        0 => app
            .colors
            .ui
            .focus_border
            .over(app.colors.bg_tabbar)
            .unwrap_or(app.colors.fg_accent),
        1 => app.colors.ui.chart_color(1, app.colors.bg_tabbar),
        2 => app.colors.ui.chart_color(0, app.colors.bg_tabbar),
        3 => app.colors.ui.chart_color(2, app.colors.bg_tabbar),
        4 => app.colors.ui.chart_color(3, app.colors.bg_tabbar),
        _ => app.colors.ui.chart_color(5, app.colors.bg_tabbar),
    };
    app.colors
        .ui
        .readable_foreground(color, app.colors.bg_tabbar, 4.5)
}

pub(crate) fn draw_controls(f: &mut Frame, app: &App, area: Rect, group: usize) {
    let Controls {
        new_desk: plus,
        desk_picker: pick,
        sidebar_toggle,
        sidebar_auto_hide,
        width,
    } = controls(app, area, group);
    let bg = app.colors.bg_tabbar;
    let hovered = |r: Rect| r.contains((app.mouse_col, app.mouse_row).into());
    let style = |r, active| {
        app.colors
            .ui
            .toolbar_style(app.colors.ui.fg_tab_active, bg, hovered(r), false, active)
            .remove_modifier(Modifier::UNDERLINED)
    };
    if !sidebar_toggle.is_empty() {
        let icon = match (app.sidebar_is_visible(), app.sidebar_right) {
            (false, _) => "◫",
            (true, false) => "◧",
            (true, true) => "◨",
        };
        f.render_widget(
            Paragraph::new(icon)
                .alignment(ratatui::layout::Alignment::Center)
                .style(style(sidebar_toggle, false)),
            sidebar_toggle,
        );
    }
    if !sidebar_auto_hide.is_empty() {
        let enabled = app.sidebar_auto_hide.enabled;
        f.render_widget(
            Paragraph::new(if enabled { "⇔" } else { "↔" })
                .alignment(ratatui::layout::Alignment::Center)
                .style(style(sidebar_auto_hide, enabled)),
            sidebar_auto_hide,
        );
    }
    if !plus.is_empty() {
        f.render_widget(Paragraph::new(" + ").style(style(plus, false)), plus);
    }
    if !pick.is_empty() {
        let label = if pick.width < 4 {
            " ▾".into()
        } else {
            format!(
                " {} ▾",
                clipped_name(app.current_desk_name(), usize::from(pick.width - 3))
            )
        };
        f.render_widget(Paragraph::new(label).style(style(pick, false)), pick);
    }
    if width > plus.width + pick.width + sidebar_toggle.width + sidebar_auto_hide.width {
        f.render_widget(
            Paragraph::new("│").style(Style::default().fg(app.colors.fg_dim).bg(bg)),
            Rect::new(area.x + width - 1, area.y, 1, 1),
        );
    }
}

fn entries(app: &App, label_width: usize) -> Vec<(String, Action)> {
    let popup = &app.desks.popup;
    let query = popup.text.to_lowercase();
    let desks = || {
        app.desks
            .items
            .iter()
            .filter(|d| !d.closed && d.window.is_none() && d.name.to_lowercase().contains(&query))
    };
    match popup.mode.as_ref() {
        Some(Mode::Switch) => desks()
            .map(|d| {
                let panes = app.groups.iter().filter(|g| g.desk == d.id).count().max(1);
                let dirty = app
                    .groups
                    .iter()
                    .filter(|g| g.desk == d.id)
                    .flat_map(|g| &g.tabs)
                    .chain(app.tabs.iter().filter(|_| app.desks.active == d.id))
                    .any(|t| t.has_unsaved_changes());
                (
                    desk_label(&d.name, panes, dirty, d.id == app.desks.active, label_width),
                    Action::Switch(d.id),
                )
            })
            .chain([
                ("Add New Desk".into(), Action::New),
                ("Rename desk…".into(), Action::Rename),
                (
                    if app.current_desk_is_empty() {
                        "Close desk"
                    } else {
                        "Close desk…"
                    }
                    .into(),
                    Action::Close,
                ),
            ])
            .collect(),
        Some(Mode::New) => vec![
            ("Empty layout".into(), Action::Create(false)),
            ("Copy layout".into(), Action::Create(true)),
        ],
        Some(Mode::Rename) => vec![("Save name".into(), Action::SaveName)],
        Some(Mode::GroupNew) => vec![("Create group".into(), Action::MakeGroup)],
        Some(Mode::Group(id)) => {
            let group = app.desks.groups.get(id);
            let mut rows = vec![
                ("Save name".into(), Action::GroupRename(*id)),
                (
                    if group.is_some_and(|g| g.collapsed) {
                        "Expand group"
                    } else {
                        "Collapse group"
                    }
                    .into(),
                    Action::Collapse(*id),
                ),
            ];
            for (color, name) in ["Accent", "Blue", "Green", "Amber", "Purple", "Cyan"]
                .iter()
                .enumerate()
            {
                rows.push((
                    format!(
                        "{} {name}",
                        if group.is_some_and(|g| g.color == color as u8) {
                            "✓"
                        } else {
                            " "
                        }
                    ),
                    Action::Color(*id, color as u8),
                ));
            }
            rows.extend([
                ("Move group to desk…".into(), Action::MoveGroup(*id)),
                ("Ungroup tabs".into(), Action::Ungroup(*id)),
                (
                    "Close group (keep pinned tabs)".into(),
                    Action::CloseGroup(*id),
                ),
            ]);
            rows
        }
        Some(Mode::AddGroup) => {
            let mut groups: Vec<_> = app
                .desks
                .groups
                .values()
                .filter(|g| {
                    g.name.to_lowercase().contains(&query)
                        && app.tabs.iter().any(|t| {
                            app.desks.membership.get(&t.editor.navigation_id) == Some(&g.id)
                        })
                })
                .collect();
            groups.sort_by_cached_key(|g| (g.name.to_lowercase(), g.id));
            groups
                .into_iter()
                .map(|g| (g.name.clone(), Action::AddGroup(g.id)))
                .chain([("+ New group…".into(), Action::MakeGroup)])
                .collect()
        }
        Some(Mode::Move { .. }) => desks()
            .filter(|d| d.id != app.desks.active)
            .map(|d| (d.name.clone(), Action::Move(d.id)))
            .chain([("+ New desk…".into(), Action::MoveNew)])
            .collect(),
        Some(Mode::Window(item)) => {
            let source = match item {
                WindowItem::Tab(view) => app.tab_window(*view),
                WindowItem::File(_) => None,
            };
            std::iter::once(crate::tab_windows::MAIN_WINDOW)
                .chain(app.desks.items.iter().filter_map(|desk| desk.window))
                .filter(|&window| Some(window) != source)
                .map(|window| (app.window_name(window), Action::Window(Some(window))))
                .chain([("New Window".into(), Action::Window(None))])
                .filter(|(label, _)| label.to_lowercase().contains(&query))
                .collect()
        }
        Some(Mode::Close) => vec![
            ("Cancel".into(), Action::Cancel),
            ("Close desk".into(), Action::ConfirmClose),
        ],
        None => Vec::new(),
    }
}

fn activate(app: &mut App, action: Action) {
    let text = app.desks.popup.text.clone();
    match action {
        Action::Switch(id) => app.switch_desk(id),
        Action::New => open(app, Mode::New),
        Action::Rename => open(app, Mode::Rename),
        Action::Close => open(app, Mode::Close),
        Action::Create(copy) => {
            app.new_desk(&text, copy);
        }
        Action::SaveName => {
            let id = app.desks.active;
            if let Some(desk) = app.desks.items.iter_mut().find(|d| d.id == id) {
                desk.name = crate::app_desks::clean_name(&text, &desk.name);
            }
            app.desks.popup = Default::default();
        }
        Action::MakeGroup => {
            if app.desks.popup.mode == Some(Mode::AddGroup) {
                open(app, Mode::GroupNew);
            } else {
                app.group_selected_tabs(&text, None);
            }
        }
        Action::AddGroup(id) => app.group_selected_tabs("", Some(id)),
        Action::GroupRename(id) => {
            if let Some(group) = app.desks.groups.get_mut(&id) {
                group.name = crate::app_desks::clean_name(&text, &group.name);
            }
            app.desks.popup = Default::default();
        }
        Action::Color(id, color) => {
            if let Some(group) = app.desks.groups.get_mut(&id) {
                group.color = color;
            }
            app.desks.popup = Default::default();
        }
        Action::Collapse(id) => {
            if let Some(group) = app.desks.groups.get_mut(&id) {
                group.collapsed = !group.collapsed;
            }
            app.desks.popup = Default::default();
        }
        Action::Ungroup(id) => {
            app.desks.membership.retain(|_, g| *g != id);
            app.desks.groups.remove(&id);
            app.desks.popup = Default::default();
        }
        Action::CloseGroup(id) => {
            let members: Vec<_> = app
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, t)| app.desks.membership.get(&t.editor.navigation_id) == Some(&id))
                .map(|(i, _)| i)
                .collect();
            app.desks.popup = Default::default();
            app.close_tabs_matching(|i| members.contains(&i));
        }
        Action::MoveGroup(id) => {
            let ids = app
                .tabs
                .iter()
                .filter(|t| app.desks.membership.get(&t.editor.navigation_id) == Some(&id))
                .map(|t| t.editor.navigation_id)
                .collect();
            open(app, Mode::Move { ids, copy: false });
        }
        Action::Move(id) => {
            if let Some(Mode::Move { ids, copy }) = app.desks.popup.mode.clone() {
                app.move_tabs_to_desk(id, copy, &ids);
            }
        }
        Action::MoveNew => {
            if let Some(Mode::Move { ids, copy }) = app.desks.popup.mode.clone() {
                let old = app.desks.active;
                let target = app.new_desk(&text, false);
                app.switch_desk(old);
                app.move_tabs_to_desk(target, copy, &ids);
                app.switch_desk(target);
            }
        }
        Action::Window(window) => {
            use crate::tab_windows::Request;
            if let Some(Mode::Window(item)) = std::mem::take(&mut app.desks.popup).mode {
                app.tab_window_request = Some(match (item, window) {
                    (WindowItem::Tab(view), Some(window)) => Request::Move { view, window },
                    (WindowItem::Tab(view), None) => Request::Open { view, point: None },
                    (WindowItem::File(path), window) => Request::OpenFile { path, window },
                });
            }
        }
        Action::ConfirmClose => app.close_desk(),
        Action::Cancel => app.desks.popup = Default::default(),
    }
}

pub(crate) fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    if crate::ui_modal::active(app).is_some() {
        app.desks.popup = Default::default();
        app.desks.group_drag = None;
        return false;
    }
    if key.code == KeyCode::Esc && app.desks.group_drag.take().is_some() {
        return true;
    }
    if app.desks.popup.mode.is_none() {
        return false;
    }
    if let Some(id) = focused_input(app) {
        app.reveal_text_input_navigation(id, key.code);
    }
    let rows = entries(app, usize::MAX);
    match key.code {
        KeyCode::Esc => app.desks.popup = Default::default(),
        KeyCode::Up | KeyCode::BackTab => {
            app.desks.popup.selected = app.desks.popup.selected.saturating_sub(1)
        }
        KeyCode::Down | KeyCode::Tab => {
            app.desks.popup.selected =
                (app.desks.popup.selected + 1).min(rows.len().saturating_sub(1))
        }
        KeyCode::Enter => {
            if let Some((_, action)) = rows.get(app.desks.popup.selected) {
                activate(app, action.clone());
            }
        }
        _ => {
            let p = &mut app.desks.popup;
            let result = p.history.edit(
                crate::text_input::TextInput::new(&mut p.text, &mut p.cursor, &mut p.anchor),
                key.code,
                key.modifiers,
                None,
            );
            if result.changed {
                p.selected = 0;
                p.scroll = 0;
            }
        }
    }
    true
}

pub(crate) fn focused_input(app: &App) -> Option<crate::text_input::TextInputId> {
    app.desks
        .popup
        .mode
        .as_ref()
        .filter(|mode| **mode != Mode::Close)
        .map(|_| crate::text_input::TextInputId::DeskPopup)
}

pub(crate) fn edit_input(
    app: &mut App,
    code: KeyCode,
    modifiers: KeyModifiers,
    paste: Option<&str>,
) -> crate::text_input::TextInputResult {
    let popup = &mut app.desks.popup;
    let result = popup.history.edit(
        crate::text_input::TextInput::new(&mut popup.text, &mut popup.cursor, &mut popup.anchor),
        code,
        modifiers,
        paste,
    );
    if result.changed {
        popup.selected = 0;
        popup.scroll = 0;
    }
    result
}

pub(crate) fn paste(app: &mut App, text: &str) -> bool {
    if app.desks.popup.mode.is_none() {
        return false;
    }
    let p = &mut app.desks.popup;
    p.history.edit(
        crate::text_input::TextInput::new(&mut p.text, &mut p.cursor, &mut p.anchor),
        KeyCode::Null,
        KeyModifiers::empty(),
        Some(text),
    );
    p.selected = 0;
    p.scroll = 0;
    true
}

pub(crate) fn handle_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    if crate::ui_modal::active(app).is_some() {
        return false;
    }
    let pos = (mouse.column, mouse.row).into();
    if app.desks.group_drag.is_some() {
        app.mouse_col = mouse.column;
        app.mouse_row = mouse.row;
    }
    if app.desks.popup.mode.is_some() {
        if matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Right)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ) && app
            .text_input_area(crate::text_input::TextInputId::DeskPopup)
            .is_some_and(|area| area.contains((mouse.column, mouse.row).into()))
            && app.handle_overlay_text_input_mouse(
                mouse.kind,
                mouse.column,
                mouse.row,
                mouse.modifiers,
            )
        {
            return true;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !app.desks.popup.area.contains(pos) {
                    app.desks.popup = Default::default();
                } else if let Some(byte) = app
                    .desks
                    .popup
                    .input_map
                    .as_ref()
                    .filter(|m| m.contains(mouse.column, mouse.row))
                    .map(|m| m.byte_at(mouse.column, mouse.row))
                {
                    let p = &mut app.desks.popup;
                    if !mouse.modifiers.contains(KeyModifiers::SHIFT) {
                        p.anchor = None;
                    } else if p.anchor.is_none() {
                        p.anchor = Some(p.cursor);
                    }
                    p.cursor = byte;
                    p.input_drag = true;
                } else if let Some((_, action)) = app
                    .desks
                    .popup
                    .hits
                    .iter()
                    .find(|(r, _)| r.contains(pos))
                    .cloned()
                {
                    activate(app, action);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if app.desks.popup.input_drag => {
                let p = &mut app.desks.popup;
                if let Some(map) = &p.input_map {
                    p.anchor.get_or_insert(p.cursor);
                    p.cursor = map.byte_at(mouse.column, mouse.row);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => app.desks.popup.input_drag = false,
            MouseEventKind::ScrollDown => {
                app.desks.popup.selected = (app.desks.popup.selected + 1)
                    .min(entries(app, usize::MAX).len().saturating_sub(1))
            }
            MouseEventKind::ScrollUp => {
                app.desks.popup.selected = app.desks.popup.selected.saturating_sub(1)
            }
            MouseEventKind::Moved => {
                if let Some(index) = app
                    .desks
                    .popup
                    .hits
                    .iter()
                    .position(|(r, _)| r.contains(pos))
                {
                    app.desks.popup.selected = app.desks.popup.scroll + index;
                }
            }
            _ => {}
        }
        return true;
    }
    let Some(area) = host_area(app) else {
        return false;
    };
    let Controls {
        new_desk: plus,
        desk_picker: pick,
        ..
    } = controls(app, area, app.desks.host);
    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
        && (plus.contains(pos) || pick.contains(pos))
    {
        open(
            app,
            if plus.contains(pos) {
                Mode::New
            } else {
                Mode::Switch
            },
        );
        return true;
    }
    let pane = app
        .groups
        .iter()
        .enumerate()
        .filter(|(i, _)| app.group_in_current_desk(*i))
        .find_map(|(i, g)| {
            let area = if i == app.active_group {
                app.tab_bar_area
            } else {
                g.tab_bar_area
            };
            area.filter(|a| a.contains(pos)).map(|a| (i, a))
        })
        .or_else(|| {
            app.tab_bar_area
                .filter(|a| a.contains(pos))
                .map(|a| (app.active_group, a))
        });
    if let Some((id, source, start, dragged)) = app.desks.group_drag {
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                let moved =
                    dragged || mouse.column.abs_diff(start.0) + mouse.row.abs_diff(start.1) >= 2;
                app.desks.group_drag = Some((id, source, start, moved));
                return true;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                app.desks.group_drag = None;
                if dragged {
                    if let Some((target, area)) = pane {
                        let hits = crate::ui_chrome_tabs::TabBarHits::for_group(app, area, target);
                        let tabs = if target == app.active_group {
                            &app.tabs
                        } else {
                            &app.groups[target].tabs
                        };
                        let before = hits
                            .tabs
                            .iter()
                            .find(|(_, r, _)| mouse.column < r.x + r.width / 2)
                            .map(|(i, _, _)| tabs[*i].editor.navigation_id);
                        app.move_named_group(id, target, before);
                    }
                } else if let Some(group) = app.desks.groups.get_mut(&id) {
                    group.collapsed = !group.collapsed;
                }
                return true;
            }
            _ => {}
        }
    }
    if let Some((pane, area)) = pane {
        let hits = crate::ui_chrome_tabs::TabBarHits::for_group(app, area, pane);
        if let Some(&(id, _)) = hits.groups.iter().find(|(_, r)| r.contains(pos)) {
            // An individual tab keeps its drag capture while crossing a group
            // header, even if its next event is a release over empty space.
            if mouse.kind == MouseEventKind::Drag(MouseButton::Left) && app.dragging_tab.is_some() {
                return false;
            }
            if mouse.kind == MouseEventKind::Up(MouseButton::Left)
                && let Some(index) = app.dragging_tab
            {
                let source = app.dragging_tab_source_group.unwrap_or(app.active_group);
                let tab = if source == app.active_group {
                    app.tabs.get(index)
                } else {
                    app.groups.get(source).and_then(|g| g.tabs.get(index))
                };
                if let Some(view) = tab.map(|t| t.editor.navigation_id) {
                    if source != pane {
                        app.move_tab_between_groups(source, index, pane);
                        if let Some(target) = app.groups.iter().enumerate().find_map(|(i, g)| {
                            g.tabs
                                .iter()
                                .any(|t| t.editor.navigation_id == view)
                                .then_some(i)
                        }) {
                            app.switch_group(target);
                        }
                    }
                    app.desks.membership.insert(view, id);
                    if let Some(tab) = app.tabs.iter_mut().find(|t| t.editor.navigation_id == view)
                    {
                        tab.preview = false;
                    }
                    app.normalize_tab_groups();
                    app.clear_drag_states();
                    return true;
                }
            }
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    app.desks.group_drag = Some((id, pane, (mouse.column, mouse.row), false))
                }
                MouseEventKind::Down(MouseButton::Right) => {
                    app.switch_group(pane);
                    open(app, Mode::Group(id));
                }
                _ => {}
            }
            return true;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && mouse
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
        {
            if let Some((index, _, _)) = hits.tab_at(mouse.column) {
                app.switch_group(pane);
                if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                    for i in app.active_tab.min(index)..=app.active_tab.max(index) {
                        app.desks
                            .selected_tabs
                            .insert(app.tabs[i].editor.navigation_id);
                    }
                } else {
                    if app.desks.selected_tabs.is_empty() {
                        if let Some(tab) = app.tabs.get(app.active_tab) {
                            app.desks.selected_tabs.insert(tab.editor.navigation_id);
                        }
                    }
                    let id = app.tabs[index].editor.navigation_id;
                    if !app.desks.selected_tabs.remove(&id) {
                        app.desks.selected_tabs.insert(id);
                    }
                }
                return true;
            }
        }
    }
    if mouse.kind == MouseEventKind::Up(MouseButton::Left)
        && app.dragging_tab.is_some()
        && !app.desks.membership.is_empty()
    {
        let view = app
            .dragging_tab
            .and_then(|i| app.tabs.get(i))
            .map(|t| t.editor.navigation_id);
        // Group membership follows the actual release target, even when the
        // pointer has not crossed the midpoint needed for a live reorder.
        if app.drag_has_moved
            && let Some((pane, area)) = pane
            && pane == app.active_group
            && app.dragging_tab_source_group.unwrap_or(app.active_group) == pane
            && let Some(source) = app.dragging_tab
            && let Some(view) = view
            && let Some((index, _, _)) =
                crate::ui_chrome_tabs::TabBarHits::new(app, area).tab_at(mouse.column)
        {
            app.tabs[source].preview = false;
            if let Some(&group) = app
                .desks
                .membership
                .get(&app.tabs[index].editor.navigation_id)
            {
                app.desks.membership.insert(view, group);
            } else {
                app.desks.membership.remove(&view);
            }
        }
        app.normalize_tab_groups();
        app.dragging_tab =
            view.and_then(|id| app.tabs.iter().position(|t| t.editor.navigation_id == id));
    }
    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
        && !mouse
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
    {
        app.desks.selected_tabs.clear();
    }
    false
}

pub(crate) fn clipped_name(name: &str, width: usize) -> String {
    if name.width() <= width {
        return name.into();
    }
    let mut result = String::new();
    let mut used = 0;
    for grapheme in name.graphemes(true) {
        let cells = grapheme.width();
        if used + cells > width.saturating_sub(1) {
            break;
        }
        result.push_str(grapheme);
        used += cells;
    }
    if width > 0 {
        result.push('…');
    }
    result
}

fn desk_label(name: &str, panes: usize, dirty: bool, active: bool, width: usize) -> String {
    let mut detail = format!(
        "  · {panes} pane{}{}",
        if panes == 1 { "" } else { "s" },
        if dirty { " · ●" } else { "" },
    );
    // Keep the count and unsaved marker visible before allocating space to the
    // name. Very narrow windows use a compact count instead of clipping it off.
    if detail.width() + 3 > width {
        detail = format!(" {panes}{}", if dirty { " ●" } else { "" });
    }
    if detail.width() + 2 > width {
        return panes.to_string();
    }
    let name_width = width.saturating_sub(2 + detail.width());
    format!(
        "{} {}{detail}",
        if active { "✓" } else { " " },
        clipped_name(name, name_width),
    )
}

pub(crate) fn draw(f: &mut Frame, app: &mut App) {
    let Some(mode) = app.desks.popup.mode.clone() else {
        if app
            .desks
            .group_drag
            .is_some_and(|(_, _, _, dragged)| dragged)
        {
            let screen = f.area();
            if screen.contains((app.mouse_col, app.mouse_row).into()) {
                f.render_widget(
                    Paragraph::new("│").style(
                        Style::default()
                            .fg(app.colors.fg_accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Rect::new(app.mouse_col, app.mouse_row, 1, 1),
                );
            }
        } else {
            draw_control_hint(f, app);
        }
        return;
    };
    let title = match mode {
        Mode::Switch => "Desks",
        Mode::New => "New Desk",
        Mode::Rename => "Rename Desk",
        Mode::GroupNew => "New Tab Group",
        Mode::Group(_) => "Tab Group",
        Mode::AddGroup => "Add to Group",
        Mode::Move { copy: true, .. } => "Also Open in Desk",
        Mode::Move { .. } => "Move to Desk",
        Mode::Window(WindowItem::Tab(_)) => "Move Tab to Window",
        Mode::Window(WindowItem::File(_)) => "Open in Window",
        Mode::Close => "Close Desk?",
    };
    let placeholder = match mode {
        Mode::New | Mode::Rename => "Desk name…",
        Mode::GroupNew | Mode::Group(_) => "Group name…",
        Mode::Close => "Files and processes stay open.",
        _ => "Type to filter…",
    };
    let screen = f.area();
    let max_width = if mode == Mode::Switch {
        screen.width
    } else {
        screen.width.min(58)
    };
    // One cell of padding on each side, plus the popup's two borders.
    let rows = entries(app, usize::from(max_width.saturating_sub(4)));
    let content_width = rows
        .iter()
        .map(|(label, _)| label.width())
        .chain([title.width(), placeholder.width()])
        .max()
        .unwrap_or(0);
    let width = (content_width + 4).max(28).min(usize::from(max_width)) as u16;
    let height = screen.height.min((rows.len() + 3).clamp(4, 18) as u16);
    let viewport = app.text_input_viewport(crate::text_input::TextInputId::DeskPopup);
    let p = &mut app.desks.popup;
    let area = Rect::new(
        p.origin.0.min(screen.right().saturating_sub(width)),
        p.origin.1.min(screen.bottom().saturating_sub(height)),
        width,
        height,
    );
    p.area = area;
    p.hits.clear();
    p.input = Rect::default();
    p.input_map = None;
    if area.width < 4 || area.height < 4 {
        return;
    }
    let surface = crate::ui_widgets::surface_background(f, area, app.colors.bg_editor);
    let bg = app
        .colors
        .ui
        .quick_background
        .over(surface)
        .unwrap_or(surface);
    let fg = app.colors.ui.quick_text_color(bg, false);
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" {title} "))
            .style(Style::default().fg(fg).bg(bg))
            .border_style(
                Style::default().fg(app.colors.ui.widget_border.border(bg).unwrap_or(bg)),
            ),
        area,
    );
    let inner = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
    p.input = Rect::new(inner.x, inner.y, inner.width, 1);
    if mode == Mode::Close {
        f.render_widget(
            Paragraph::new(placeholder).style(
                Style::default()
                    .fg(app.colors.ui.description_color(bg))
                    .bg(bg),
            ),
            p.input,
        );
        p.input_map = None;
    } else {
        p.input_map = Some(
            crate::ui_widgets::InputField::new(&p.text)
                .viewport(viewport)
                .theme_colors(&app.colors)
                .prefix(" ", fg)
                .placeholder_text(placeholder)
                .cursor_pos(p.cursor)
                .selection_range(App::inline_selection_range(p.cursor, p.anchor))
                .render(f, p.input),
        );
    }
    let visible = usize::from(inner.height.saturating_sub(1));
    p.selected = p.selected.min(rows.len().saturating_sub(1));
    if p.selected < p.scroll {
        p.scroll = p.selected;
    } else if p.selected >= p.scroll + visible {
        p.scroll = (p.selected + 1).saturating_sub(visible);
    }
    for (i, (label, action)) in rows.into_iter().enumerate().skip(p.scroll).take(visible) {
        let rect = Rect::new(inner.x, inner.y + 1 + (i - p.scroll) as u16, inner.width, 1);
        let selected = i == p.selected;
        let row_bg = if selected {
            app.colors.ui.quick_focus_background.over(bg).unwrap_or(bg)
        } else {
            bg
        };
        let style = Style::default()
            .fg(app.colors.ui.quick_text_color(row_bg, selected))
            .bg(row_bg);
        f.render_widget(Paragraph::new(format!(" {}", label)).style(style), rect);
        p.hits.push((rect, action));
    }
    if let Some(map) = p.input_map.clone() {
        app.register_text_input(crate::text_input::TextInputId::DeskPopup, map);
    }
}

pub(crate) fn command(app: &mut App, id: &str) -> bool {
    if app.detached_window_id().is_some() && id.starts_with("desk_") {
        return true;
    }
    match id {
        "desk_new" => open(app, Mode::New),
        "desk_switch" => open(app, Mode::Switch),
        "desk_rename" => open(app, Mode::Rename),
        "desk_previous" => {
            if let Some(id) = app.desks.previous {
                app.switch_desk(id);
            }
        }
        "desk_duplicate" => {
            let name = format!("{} copy", app.current_desk_name());
            app.new_desk(&name, true);
        }
        "desk_close" => open(app, Mode::Close),
        "desk_reopen" => app.reopen_desk(),
        "tab_group_remove" => {
            let ids = app
                .tabs
                .iter()
                .filter(|t| app.desks.selected_tabs.contains(&t.editor.navigation_id))
                .map(|t| t.editor.navigation_id)
                .collect::<Vec<_>>();
            if ids.is_empty() {
                if let Some(tab) = app.tabs.get(app.active_tab) {
                    app.desks.membership.remove(&tab.editor.navigation_id);
                }
            } else {
                for id in ids {
                    app.desks.membership.remove(&id);
                }
            }
            app.normalize_tab_groups();
            app.desks.selected_tabs.clear();
        }
        "tab_group_new" => open(app, Mode::GroupNew),
        "tab_group_add" => open(app, Mode::AddGroup),
        "tab_group_edit" => {
            if let Some(id) = app
                .tabs
                .get(app.active_tab)
                .and_then(|t| app.tab_group(t))
                .map(|g| g.id)
            {
                open(app, Mode::Group(id));
            }
        }
        "tab_move_desk" | "tab_copy_desk" => {
            let ids = app
                .tabs
                .iter()
                .filter(|t| app.desks.selected_tabs.contains(&t.editor.navigation_id))
                .map(|t| t.editor.navigation_id)
                .collect::<Vec<_>>();
            let ids = if ids.is_empty() {
                app.tabs
                    .get(app.active_tab)
                    .map(|t| vec![t.editor.navigation_id])
                    .unwrap_or_default()
            } else {
                ids
            };
            open(
                app,
                Mode::Move {
                    ids,
                    copy: id == "tab_copy_desk",
                },
            );
        }
        _ => return false,
    }
    true
}

fn draw_control_hint(f: &mut Frame, app: &App) {
    if crate::ui_modal::active(app).is_some()
        || app.palette.active
        || app.menu_open
        || app.tab_context_active
        || app.desks.group_drag.is_some()
    {
        return;
    }
    let Some(Controls {
        new_desk: plus,
        desk_picker: pick,
        sidebar_toggle,
        sidebar_auto_hide,
        ..
    }) = visible_controls(app)
    else {
        return;
    };
    let pos = (app.mouse_col, app.mouse_row).into();
    let (button, label) = if plus.contains(pos) {
        (plus, "New Desk")
    } else if pick.contains(pos) {
        (pick, "Switch Desk")
    } else if sidebar_toggle.contains(pos) {
        (
            sidebar_toggle,
            if app.sidebar_is_visible() {
                "Hide Sidebar"
            } else {
                "Show Sidebar"
            },
        )
    } else if sidebar_auto_hide.contains(pos) {
        (
            sidebar_auto_hide,
            if app.sidebar_auto_hide.enabled {
                "Disable Sidebar Auto-hide"
            } else {
                "Enable Sidebar Auto-hide"
            },
        )
    } else {
        return;
    };
    let screen = f.area();
    let width = (label.width() as u16 + 2).min(screen.width);
    let rect = Rect::new(
        button.x.min(screen.right().saturating_sub(width)),
        button.bottom().min(screen.bottom().saturating_sub(1)),
        width,
        1,
    );
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(format!(" {label} ")).style(
            Style::default()
                .fg(app.colors.fg_text)
                .bg(app.colors.bg_dark),
        ),
        rect,
    );
}
