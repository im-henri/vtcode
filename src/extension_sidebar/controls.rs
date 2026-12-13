//! Keep navigation, filter, source and branch hit boxes identical to their paint bounds.
use super::*;
use std::ops::Range;

pub(super) struct Group {
    pub views: Vec<usize>,
    pub last: usize,
}

pub(super) fn groups(views: &[View]) -> Vec<Group> {
    if !views.iter().any(|v| !v.group.is_empty()) {
        return Vec::new();
    }
    let mut groups = Vec::<Group>::new();
    for (i, v) in views.iter().enumerate() {
        if let Some(g) = groups.iter_mut().find(|g| {
            let item = &views[g.last];
            item.owner == v.owner && item.group == v.group
        }) {
            g.views.push(i);
        } else {
            groups.push(Group {
                views: vec![i],
                last: i,
            });
        }
    }
    groups
}

impl View {
    pub(super) fn caption(&self) -> &str {
        self.title.rsplit(" · ").next().unwrap_or(&self.title)
    }
    fn group_caption(&self) -> &str {
        if self.group.is_empty() {
            &self.provider
        } else {
            &self.group
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Control {
    Back,
    Pin,
    Sources,
    Files(usize),
    Refresh,
    PickFolder,
    PickList,
    Group(usize),
    View(usize),
    Filter,
    Clear,
}

struct Button {
    control: Control,
    x: Range<usize>,
    y: usize,
    text: String,
    active: bool,
}

pub(super) struct Header {
    buttons: Vec<Button>,
    title: Range<usize>,
    width: usize,
    filter_y: usize,
}

impl State {
    pub(super) fn files_index(&self) -> Option<usize> {
        let current = self.views.get(self.current)?;
        self.views
            .iter()
            .position(|v| v.source_browser && v.owner == current.owner)
    }

    pub(super) fn has_sources(&self) -> bool {
        self.scope.is_some() || self.files_index().is_some()
    }
    pub(super) fn file_browser(&self) -> bool {
        self.views
            .get(self.current)
            .is_some_and(|view| view.source_browser)
    }
    pub(super) fn scope_row(&self) -> usize {
        1 + usize::from(self.views.len() > 1) + usize::from(self.groups.len() > 1)
    }
    pub(super) fn first_row(&self) -> usize {
        self.scope_row() + 1 + usize::from(self.has_sources()) + usize::from(self.file_browser())
    }
    pub(super) fn source_first(&self) -> bool {
        self.views.get(self.current).is_some_and(|v| v.source_first)
    }
    pub(super) fn grouped(&self) -> bool {
        !self.groups.is_empty()
    }
}

impl Header {
    pub(super) fn new(s: &State, width: usize) -> Self {
        let filter_y = s.first_row() - 1;
        let mut h = Self {
            buttons: Vec::new(),
            title: 0..width,
            width,
            filter_y,
        };
        if s.trail.depth() > 0 && width >= 18 {
            h.push(Control::Back, 0..7, 0, "‹ Back", false);
            h.title.start = 7;
        }
        if s.file_browser() && s.scope.is_some() && width >= 22 {
            let size = if width >= 31 { 11 } else { 4 };
            h.push(
                Control::Refresh,
                width - size..width,
                0,
                if size == 11 { "↻ Refresh" } else { "↻" },
                false,
            );
            h.title.end = width - size;
        } else if !s.file_browser() && s.document.is_some() && width >= 18 {
            h.push(
                Control::Pin,
                width - 8..width,
                0,
                if s.pinned { "Unpin" } else { "◇ Pin" },
                s.pinned,
            );
            h.title.end = width - 8;
        }
        let tool = if s.file_browser() {
            s.previous_view
                .filter(|&i| i < s.views.len())
                .unwrap_or_else(|| {
                    s.groups
                        .iter()
                        .find(|g| g.views.contains(&s.current))
                        .map_or(s.current, |g| g.last)
                })
        } else {
            s.current
        };
        if s.groups.len() > 1 {
            h.band(
                s.groups.iter().map(|g| {
                    (
                        Control::Group(g.last),
                        s.views[g.last].group_caption(),
                        !s.file_browser() && g.views.contains(&s.current),
                    )
                }),
                1,
            );
        }
        if s.views.len() > 1 {
            if let Some(g) = s.groups.iter().find(|g| g.views.contains(&tool)) {
                h.band(
                    g.views
                        .iter()
                        .filter(|&&i| !s.views[i].source_browser)
                        .map(|&i| (Control::View(i), s.views[i].caption(), i == s.current)),
                    s.scope_row() - 1,
                );
            } else {
                for (i, l, r) in tabs(s, width) {
                    h.push(
                        Control::View(i),
                        l..r,
                        1,
                        s.views[i].caption(),
                        s.current == i,
                    );
                }
            }
        }
        if s.has_sources() {
            if let Some(files) = s.files_index() {
                let end = width.saturating_sub(if width < 30 { 2 } else { 3 });
                h.push(
                    Control::Files(if s.file_browser() { tool } else { files }),
                    0..end,
                    s.scope_row(),
                    "",
                    s.file_browser(),
                );
                h.push(Control::Sources, end..width, s.scope_row(), "⋯", false);
            } else {
                h.push(Control::Sources, 0..width, s.scope_row(), "", false);
            }
            if s.file_browser() {
                let (folder, list) = if width >= 35 {
                    ("Choose folder…", "Choose file list…")
                } else if width >= 28 {
                    ("Set folder…", "Set file list…")
                } else {
                    ("Folder…", "File list…")
                };
                if s.views[s.current].file_lists {
                    let mid = width.saturating_sub(4) / 2;
                    h.push(Control::PickFolder, 0..mid, filter_y - 1, folder, false);
                    h.push(
                        Control::PickList,
                        (mid + 1).min(width)..width,
                        filter_y - 1,
                        list,
                        false,
                    );
                } else {
                    h.push(
                        Control::PickFolder,
                        0..width,
                        filter_y - 1,
                        "Choose folder…",
                        false,
                    );
                }
            }
        }
        let clear = if !s.filter.is_empty() || s.filtering {
            width.min(4)
        } else {
            0
        };
        if s.file_browser() && s.scope.is_none() {
            return h;
        }
        h.push(Control::Filter, 0..width - clear, filter_y, "", false);
        if clear > 0 {
            h.push(Control::Clear, width - clear..width, filter_y, "×", false);
        }
        h
    }

    fn push(&mut self, control: Control, x: Range<usize>, y: usize, text: &str, active: bool) {
        if !x.is_empty() {
            self.buttons.push(Button {
                control,
                text: clip(text, x.len()),
                x,
                y,
                active,
            });
        }
    }

    fn band<'a>(&mut self, items: impl Iterator<Item = (Control, &'a str, bool)>, y: usize) {
        let items: Vec<_> = items.collect();
        if items.is_empty() {
            return;
        }
        let count = items.len().min((self.width / 6).max(1));
        let current = items.iter().position(|i| i.2).unwrap_or_default();
        let first = current.saturating_sub(count / 2).min(items.len() - count);
        let visible = &items[first..first + count];
        let needed = visible
            .iter()
            .map(|(_, text, _)| text.width() + 1)
            .sum::<usize>();
        let mut left = 0;
        for (i, &(control, label, active)) in visible.iter().enumerate() {
            let right = if needed <= self.width {
                let extra = self.width - needed;
                left + label.width() + 1 + extra * (i + 1) / count - extra * i / count
            } else {
                self.width * (i + 1) / count
            };
            let text = if right - left < label.width() {
                label.split(" & ").next().unwrap_or(label)
            } else {
                label
            };
            self.push(control, left..right, y, text, active);
            left = right;
        }
    }

    pub(super) fn at(&self, x: usize, y: usize) -> Option<Control> {
        self.buttons
            .iter()
            .find(|b| b.y == y && b.x.contains(&x))
            .map(|b| b.control)
    }

    pub(super) fn draw(&self, f: &mut Frame, app: &App, area: Rect) {
        let s = &app.custom_sidebar;
        let ui = &app.colors.ui;
        let bg = app.colors.bg_sidebar;
        let base = Style::default().bg(bg).fg(ui.sidebar_text_color(bg));
        let accent = |idx| ui.readable_foreground(ui.chart_color(idx, bg), bg, 4.5);
        let bold = Modifier::BOLD;
        let w = self.width;
        let rect = |x: Range<usize>, y: usize| {
            Rect::new(
                area.x + x.start as u16,
                area.y + y as u16,
                x.len() as u16,
                1,
            )
        };
        let Some(view) = s.views.get(s.current) else {
            return;
        };
        let title = if s.grouped() {
            &view.provider
        } else {
            &view.title
        };
        let prefix = if self.title.start == 0 { " ◈ " } else { "" };
        let name = clip(title, self.title.len().saturating_sub(prefix.width()));
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(prefix, base.fg(accent(3))),
                Span::styled(name, base.add_modifier(bold)),
            ])),
            rect(self.title.clone(), 0),
        );
        let mouse = (app.mouse_col, app.mouse_row).into();
        let mut preview = s.current;
        let mut search_hover = false;
        let mut source_hover = false;
        for b in &self.buttons {
            if b.y >= area.height as usize {
                continue;
            }
            let target = rect(b.x.clone(), b.y);
            let over = target.contains(mouse);
            let mut style = ui.list_row_style(ui.sidebar_foreground, bg, b.active, true, over);
            match b.control {
                Control::Sources if !b.text.is_empty() => {
                    style = style.fg(accent(1)).add_modifier(bold);
                }
                Control::Files(_) | Control::Sources => {
                    source_hover = over;
                    let prefix = if matches!(b.control, Control::Files(_)) {
                        if b.x.len() < 28 {
                            if s.file_browser() {
                                "▾ Files"
                            } else {
                                "▸ Files"
                            }
                        } else if s.file_browser() {
                            " ▾ Files "
                        } else {
                            " ▸ Files "
                        }
                    } else {
                        ""
                    };
                    let w = b.x.len().saturating_sub(prefix.width());
                    let Some(info) = &s.scope else {
                        let label = if w >= 18 && !s.file_browser() {
                            "Choose sources…"
                        } else {
                            ""
                        };
                        f.render_widget(
                            Paragraph::new(Line::from(vec![
                                Span::styled(prefix, style.add_modifier(bold)),
                                Span::styled(label, style),
                            ]))
                            .style(style),
                            target,
                        );
                        continue;
                    };
                    let list = matches!(info.active, crate::lsp::wasm::Choice::List(_));
                    let kind = if list { "List" } else { "Folder" };
                    let name = info
                        .active
                        .path()
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy();
                    let alert = info.warning.is_some() || info.limited || info.skipped != 0;
                    let status = if info.warning.is_some() {
                        "List rejected".to_owned()
                    } else if info.limited {
                        "Partial".to_owned()
                    } else if info.skipped != 0 {
                        format!("{} skipped", info.skipped)
                    } else if info.relocated {
                        "Rebased".into()
                    } else {
                        String::new()
                    };
                    let more = if prefix.is_empty() { " ▾ " } else { "" };
                    let suffix = if status.is_empty() {
                        let unit = if !prefix.is_empty() {
                            ""
                        } else if info.count == 1 {
                            " file"
                        } else {
                            " files"
                        };
                        format!("  {}{unit}{more}", info.count)
                    } else {
                        format!("  {} · {status}{more}", info.count)
                    };
                    let suffix = if w >= kind.len() + suffix.width() + 2 + name.width().min(20) {
                        suffix
                    } else if alert {
                        format!(" {} !{more}", info.count)
                    } else {
                        format!(" {}{more}", info.count)
                    };
                    let kind = if w >= kind.len() + suffix.width() + 5 {
                        format!(" {kind} ")
                    } else if list {
                        "≡ ".into()
                    } else {
                        "▰ ".into()
                    };
                    let room = w.saturating_sub(kind.width() + suffix.width());
                    let label = symbol_label(&name, room);
                    let gap = room.saturating_sub(label.width());
                    let surface = style.bg.unwrap_or(bg);
                    let tone = if alert {
                        2
                    } else if list {
                        3
                    } else {
                        1
                    };
                    let mark = style.fg(ui.readable_foreground(
                        ui.chart_color(tone, surface),
                        surface,
                        4.5,
                    ));
                    f.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled(prefix, style.add_modifier(bold)),
                            Span::styled(kind, mark),
                            Span::styled(format!("{label}{}", " ".repeat(gap)), style),
                            Span::styled(suffix, mark),
                        ]))
                        .style(style),
                        target,
                    );
                    continue;
                }
                Control::PickFolder | Control::PickList => {
                    let fill =
                        crate::app_theme::lerp_color(bg, accent(1), if over { 0.24 } else { 0.09 });
                    style = base.bg(fill).fg(ui.readable_foreground(
                        ui.chart_color(1, fill),
                        fill,
                        4.5,
                    ));
                    if over {
                        style = style.add_modifier(Modifier::UNDERLINED | bold);
                    }
                }
                Control::Filter | Control::Clear => {
                    search_hover |= over;
                    continue;
                }
                Control::Group(i) | Control::View(i) => {
                    if over {
                        preview = i;
                    }
                    if s.grouped() && matches!(b.control, Control::View(_)) {
                        style = ui.list_row_style(ui.sidebar_foreground, bg, false, true, over);
                        if b.active {
                            let surface = style.bg.unwrap_or(bg);
                            style = style
                                .fg(ui.readable_foreground(
                                    ui.chart_color(1, surface),
                                    surface,
                                    4.5,
                                ))
                                .add_modifier(bold | Modifier::UNDERLINED);
                        }
                    } else if b.active {
                        style = style.add_modifier(bold);
                        if !s.grouped() {
                            style = style.add_modifier(Modifier::UNDERLINED);
                        }
                    }
                }
                _ if !b.active => style = style.fg(accent(1)),
                _ => style = style.add_modifier(bold),
            }
            f.render_widget(
                Paragraph::new(b.text.as_str()).centered().style(style),
                target,
            );
        }
        if self.filter_y >= area.height as usize {
            return;
        }
        if s.file_browser() && s.scope.is_none() {
            return;
        }
        let field = rect(0..w, self.filter_y);
        let desc = &s.views[preview].description;
        if s.filter.is_empty()
            && !s.filtering
            && !desc.is_empty()
            && (!s.file_browser() || source_hover || preview != s.current)
        {
            let style = ui.list_row_style(ui.sidebar_foreground, bg, false, true, search_hover);
            let muted = style.fg(ui.description_color(style.bg.unwrap_or(bg)));
            let button = if w >= desc.width() + 12 {
                " ⌕ Filter "
            } else {
                " ⌕ "
            };
            let path;
            let message = if source_hover && let Some(info) = &s.scope {
                let location = info.active.path();
                let relative = location
                    .strip_prefix(&app.lsp_manager.workspace_root)
                    .unwrap_or(location);
                path = if relative.as_os_str().is_empty() {
                    "Workspace folder".to_string()
                } else {
                    symbol_label(
                        &relative.to_string_lossy(),
                        w.saturating_sub(1 + button.width()),
                    )
                };
                info.warning.unwrap_or(&path)
            } else if search_hover && s.grouped() {
                "Filter by name, group or detail"
            } else if search_hover {
                "Type to filter"
            } else {
                desc
            };
            let label = clip(message, w.saturating_sub(1 + button.width()));
            let gap = w.saturating_sub(label.width() + button.width() + 1);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!(" {label}{}", " ".repeat(gap)), muted),
                    Span::styled(button, style.fg(accent(1))),
                ]))
                .style(style),
                field,
            );
            return;
        }
        let input = ui.input_style(bg);
        let surface = input.bg.unwrap_or(bg);
        let hint = input.fg(ui.readable_foreground(ui.chart_color(1, surface), surface, 4.5));
        let mut spans = vec![Span::styled(" ⌕ ", hint)];
        if s.filter.is_empty() && !s.filtering {
            spans.push(Span::styled(
                if s.file_browser() {
                    "Filter files and folders"
                } else {
                    "Type to filter"
                },
                input.fg(ui.input_placeholder_color(bg)),
            ));
        } else {
            let suffix = if w >= 14 && !s.filter.is_empty() {
                format!(" {}  × ", s.matches)
            } else {
                "  × ".into()
            };
            let room = w.saturating_sub(3 + suffix.width());
            let mut query = if s.filter.is_empty() {
                "Type to filter"
            } else {
                s.filter.as_str()
            };
            while query.width() > room {
                query = &query[query.chars().next().unwrap().len_utf8()..];
            }
            spans.push(Span::raw(format!(
                "{query}{}",
                " ".repeat(room.saturating_sub(query.width()))
            )));
            spans.push(Span::styled(suffix, hint.add_modifier(bold)));
        }
        f.render_widget(Paragraph::new(Line::from(spans)).style(input), field);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RowTarget {
    Toggle,
    Branch,
    Follow,
    Source,
    View(usize),
    Command,
    Info,
}

/// Limit indentation before truncating a deep node's name or clipping its action.
pub(super) fn shown_depth(row: &Row, width: usize) -> u8 {
    row.depth
        .min((width.saturating_sub(if width >= 32 { 29 } else { 22 }) / 2).min(6) as u8)
}

impl State {
    pub(super) fn action_label(&self, idx: usize, width: usize) -> &'static str {
        let r = self.row(idx);
        if !self.source_first() || !self.can_navigate(idx) || r.location.is_none() {
            return "";
        }
        match &r.navigation {
            Some(Navigation::Push(_)) if width >= 32 => " Follow › ",
            Some(Navigation::Back(_)) if width >= 32 => " ‹ Back ",
            Some(Navigation::Push(_)) => " › ",
            Some(Navigation::Back(_)) => " ‹ ",
            None => "",
        }
    }

    pub(super) fn row_target(&self, idx: usize, width: usize, x: Option<usize>) -> RowTarget {
        let r = self.row(idx);
        if r.kind == "section" {
            return if self.filter.is_empty() {
                RowTarget::Toggle
            } else {
                RowTarget::Info
            };
        }
        if let Some(x) = x {
            let start = usize::from(shown_depth(r, width)) * 2;
            if self.branch_at(idx).is_some() && width >= 18 && x <= start + 2 {
                return RowTarget::Branch;
            }
            let action = self.action_label(idx, width);
            if !action.is_empty() && x >= width.saturating_sub(action.width() + 1) {
                return RowTarget::Follow;
            }
        }
        if self.can_navigate(idx)
            && r.navigation.is_some()
            && (!self.source_first() || r.location.is_none())
        {
            RowTarget::Follow
        } else if r.location.is_some() {
            RowTarget::Source
        } else if r.command.is_some() {
            RowTarget::Command
        } else if let Some(id) = &r.open_view
            && self.can_navigate(idx)
            && self.trail.depth() == 0
            && let Some(view) = self.views.get(self.current)
            && view.inspect
            && view.language.is_some()
            && let Some(next) = self.views.iter().position(|v| {
                v.owner == view.owner
                    && v.language == view.language
                    && v.inspect
                    && v.id == *id
                    && v.id != view.id
            })
        {
            RowTarget::View(next)
        } else {
            RowTarget::Info
        }
    }
}

pub(super) fn footer(f: &mut Frame, app: &App, area: Rect, over: Option<(usize, RowTarget)>) {
    let s = &app.custom_sidebar;
    let ui = &app.colors.ui;
    let bg = app.colors.bg_sidebar;
    let w = area.width as usize;
    let room = w.saturating_sub(2);
    let muted = Style::default().bg(bg).fg(ui.description_color(bg));
    let accent = muted.fg(ui.readable_foreground(ui.chart_color(1, bg), bg, 4.5));
    let selected = over
        .or_else(|| {
            let &i = s.visible.get(s.selected)?;
            (app.active_pane == ActivePane::Explorer).then(|| (i, s.row_target(i, w, None)))
        })
        .or_else(|| {
            s.visible
                .iter()
                .skip(s.scroll)
                .take(s.height)
                .find(|&&i| s.row(i).kind == "focus" && s.row(i).location.is_some())
                .map(|&i| (i, RowTarget::Source))
        });
    let peek_rows = preview::height(s, area);
    let mut desc = String::new();
    let mut help = if s.file_browser() {
        "Alt+S  Sources    F5  Refresh"
    } else if s.pinned {
        "Space  Resume following"
    } else {
        "↗ Open source   ▸ Expand"
    };
    if let Some((idx, target)) = selected {
        let row = s.row(idx);
        match target {
            RowTarget::Toggle => {
                desc = format!(
                    "{} {}",
                    if s.is_folded(row) {
                        "Expand"
                    } else {
                        "Collapse"
                    },
                    row.label
                );
                help = "Enter  Fold or expand";
            }
            RowTarget::Source => {
                if let Some(loc) = &row.location {
                    let path = loc.uri.to_file_path().ok();
                    let file = path
                        .as_deref()
                        .and_then(|p| {
                            if s.file_browser() {
                                p.strip_prefix(&app.lsp_manager.workspace_root)
                                    .ok()
                                    .map(|p| p.as_os_str())
                            } else {
                                p.file_name()
                            }
                        })
                        .and_then(|n| n.to_str())
                        .unwrap_or_else(|| loc.uri.path().rsplit('/').next().unwrap_or_default());
                    let line = format!(" · L{}", u64::from(loc.range.start.line) + 1);
                    let here = app.editor().is_some_and(|e| {
                        path.is_some()
                            && e.file_path == path
                            && e.cursor_line == loc.range.start.line as usize
                            && crate::lsp_positions::to_utf16(&e.rope, e.cursor_line, e.cursor_col)
                                == loc.range.start.character
                    });
                    let verb = if here { "Here" } else { "Open" };
                    desc = format!(
                        "{verb} {}{line}",
                        symbol_label(file, room.saturating_sub(5 + line.width()))
                    );
                }
                help = if matches!(row.navigation, Some(Navigation::Back(_))) && s.can_navigate(idx)
                {
                    "Shift+Enter  Back in sidebar"
                } else if row.navigation.is_some() && s.can_navigate(idx) {
                    if w >= 36 {
                        "Enter  Open    Shift+Enter  Follow"
                    } else {
                        "Shift+Enter  Follow"
                    }
                } else if w >= 35 {
                    "Enter  Open    Right-click  More"
                } else {
                    "Enter  Open source"
                };
            }
            RowTarget::Branch => {
                let expanded = row
                    .branch
                    .as_ref()
                    .is_some_and(|k| s.trail.expanded.contains(k));
                desc = format!(
                    "{} {}",
                    if expanded { "Collapse" } else { "Expand" },
                    row.label
                );
                help = if expanded {
                    "←  Collapse branch"
                } else {
                    "→  Expand in sidebar"
                };
            }
            RowTarget::Follow => {
                desc = if matches!(row.navigation, Some(Navigation::Back(_))) {
                    format!("Back to {}", row.label)
                } else if row.location.is_none() {
                    row.label.clone()
                } else {
                    format!("Follow {}", row.label)
                };
                help = if row.location.is_some() && s.source_first() {
                    "Shift+Enter  In sidebar only"
                } else {
                    "Enter  In sidebar only"
                };
            }
            RowTarget::View(next) => {
                let name = s.views[next].caption();
                desc = if let Some(focus) = s.inspect.iter().find(|r| r.kind == "focus") {
                    format!("Show {name} for {}", focus.label)
                } else {
                    format!("Show {name}")
                };
                help = "Enter  In sidebar only";
            }
            RowTarget::Command => {
                desc = row.label.clone();
                help = "Enter  Run command";
            }
            RowTarget::Info if row.kind == "section" => {
                desc = "Clear filter to fold sections".into()
            }
            RowTarget::Info => {}
        }
    }
    if s.file_browser() && s.scope.is_none() {
        desc.clear();
        help = "Alt+S  Choose sources";
    } else if !s.status.is_empty() {
        desc.clone_from(&s.status);
    } else if s.filtering || !s.filter.is_empty() {
        if desc.is_empty() {
            desc = format!("{} matches", s.matches);
        }
        help = if w >= 33 && matches!(selected, Some((_, RowTarget::Source))) {
            "Enter  Open    Esc  Clear filter"
        } else {
            "Esc  Clear filter"
        };
    } else if s.keyboard_at.is_none()
        && area.contains((app.mouse_col, app.mouse_row).into())
        && app.mouse_row == area.y
        && w >= 18
        && app.mouse_col >= area.right() - 8
        && (s.document.is_some() || s.file_browser())
    {
        desc = if s.file_browser() {
            "Rescan the selected sources"
        } else if s.pinned {
            "Resume following the editor"
        } else {
            "Keep results while browsing"
        }
        .into();
        help = if s.file_browser() {
            "F5  Refresh"
        } else {
            "Space  Toggle pin"
        };
    } else if over.is_none() && app.active_pane != ActivePane::Explorer && selected.is_some() {
        help = if s.pinned {
            "Unpin to follow the editor"
        } else {
            "↗ Open source   ▸ Expand"
        };
    } else if desc.is_empty() {
        desc = if s.pinned {
            "Pinned to this result".into()
        } else {
            "Following the editor".into()
        };
    }
    let line = |y| Rect::new(area.x, y, area.width, 1);
    if area.height >= 14 {
        let source = selected.filter(|&(i, target)| {
            target == RowTarget::Source && s.row(i).location.is_some() && s.status.is_empty()
        });
        let mut offset = 0;
        if peek_rows > 0
            && let Some((i, _)) = source
        {
            offset = preview::draw(f, app, area, i, peek_rows);
        }
        f.render_widget(
            Paragraph::new(format!(" {}", symbol_label(&desc, room))).style(accent),
            line(area.bottom() - 2 - offset),
        );
    }
    f.render_widget(
        Paragraph::new(format!(" {}", clip(help, room))).style(muted),
        line(area.bottom() - 1),
    );
}
