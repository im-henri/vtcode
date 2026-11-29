//! Review comments in the editor: a summary after each commented line, and a
//! thread view inserted below the line.
//!
//! Like the change peek, the view shifts the drawn rows and takes all input
//! while open, so the document-to-screen mapping never sees shifted rows.
use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    app::{App, TabKind},
    extension_comments::{self as comments, CommentSet, Event, Placed},
    extension_services::clean_text,
    text_input::{TextInput, TextInputHistory},
    ui_service_prompt::wrap,
};

const MAX_TEXT: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Reply,
    Done,
    Reopen,
    Edit,
    Delete,
    Previous,
    Next,
    Close,
    Save,
    Resolved,
    Cancel,
}

struct Compose {
    extension: String,
    event: Event,
    original: String,
    text: String,
    cursor: usize,
    selection: Option<usize>,
    history: TextInputHistory,
    /// Escape was pressed once on unsaved text.
    discard: bool,
}

pub(crate) struct Peek {
    file: PathBuf,
    /// Extension and thread. `None` while writing a new thread.
    thread: Option<(String, String)>,
    /// Only used for a new thread; existing ones follow their code.
    line: usize,
    label: String,
    compose: Option<Compose>,
    focus: usize,
    scroll: usize,
    max_scroll: usize,
    /// Delete was chosen once.
    delete: bool,
    area: Rect,
    hits: Vec<(Rect, Action)>,
}

fn compose(extension: &str, event: Event, text: String) -> Compose {
    Compose {
        extension: extension.to_owned(),
        event,
        original: text.clone(),
        cursor: text.len(),
        text,
        selection: None,
        history: TextInputHistory::default(),
        discard: false,
    }
}

impl Peek {
    fn new(file: PathBuf, line: usize) -> Self {
        Self {
            file,
            thread: None,
            line,
            label: String::new(),
            compose: None,
            focus: 0,
            scroll: 0,
            max_scroll: 0,
            delete: false,
            area: Rect::default(),
            hits: Vec::new(),
        }
    }

    fn placed(&self, app: &App) -> Option<Placed> {
        let (extension, thread) = self.thread.as_ref()?;
        comments::placed(app, &self.file)
            .into_iter()
            .find(|item| item.extension == *extension && item.thread().id == *thread)
    }
}

fn active_file(app: &App) -> Option<PathBuf> {
    app.tabs
        .get(app.active_tab)
        .filter(|tab| tab.kind == TabKind::File && !app.should_render_diff_for_active_editor())
        .and_then(|tab| tab.editor.file_path.clone())
}

pub(crate) fn captures(app: &App) -> bool {
    app.comment_peek.is_some()
        && app.service_prompt.is_none()
        && crate::ui_modal::active(app).is_none()
}

/// The last screen row of a buffer line, below any sticky headers.
fn screen_row(app: &mut App, line: usize, height: u16) -> Option<u16> {
    let top = app.cached_sticky_lines.len() as u16;
    let editor = app.editor_mut()?;
    (top..height).rev().find(|&row| {
        editor
            .source_line_at_screen(usize::from(row))
            .is_some_and(|(found, _)| found == line)
    })
}

/// Put the cursor on a line and leave room for the view below it.
fn reveal(app: &mut App, line: usize) {
    let height = app.code_area.map_or(0, |area| area.height);
    let visible =
        screen_row(app, line, height).is_some_and(|row| u32::from(row) * 2 <= u32::from(height));
    if let Some(editor) = app.editor_mut() {
        editor.clear_selection();
        editor.set_cursor(line, 0);
        if !visible {
            editor.center_cursor();
        }
    }
    app.active_pane = crate::app::ActivePane::Editor;
}

fn open(app: &mut App, file: PathBuf, item: &Placed) {
    reveal(app, item.line);
    let mut peek = Peek::new(file, item.line);
    peek.thread = Some((item.extension.clone(), item.thread().id.clone()));
    app.hunk_popup_active = false;
    app.comment_peek = Some(peek);
}

pub(crate) fn open_at_cursor(app: &mut App) {
    let Some(line) = app.editor().map(|editor| editor.cursor_line) else {
        return;
    };
    open_line(app, line);
}

fn open_line(app: &mut App, line: usize) {
    let Some(file) = active_file(app) else {
        app.notify("Open a file first");
        return;
    };
    let items = comments::placed(app, &file);
    // Unresolved threads come first when several share a line.
    match items
        .iter()
        .filter(|item| item.line == line)
        .min_by_key(|item| !item.thread().unresolved)
    {
        Some(item) => open(app, file, item),
        None => app.notify("No comments on this line"),
    }
}

pub(crate) fn add_at_cursor(app: &mut App) {
    let (Some(file), Some(line)) = (
        active_file(app),
        app.editor().map(|editor| editor.cursor_line),
    ) else {
        app.notify("Open a file first");
        return;
    };
    match comments::new_target(app, line) {
        Ok((extension, set, event)) => {
            reveal(app, line);
            let mut peek = Peek::new(file, line);
            peek.label = set.label.clone();
            peek.compose = Some(compose(&extension, event, String::new()));
            app.hunk_popup_active = false;
            app.comment_peek = Some(peek);
        }
        Err(reason) => app.notify(reason),
    }
}

/// Go to the next or previous thread, continuing into other files.
pub(crate) fn go(app: &mut App, forward: bool) {
    let file = active_file(app);
    if let Some(file) = &file {
        let items = comments::placed(app, file);
        let open_thread = app
            .comment_peek
            .as_ref()
            .and_then(|peek| peek.thread.as_ref());
        let current = open_thread.and_then(|(extension, thread)| {
            items
                .iter()
                .position(|item| item.extension == *extension && item.thread().id == *thread)
        });
        let line = app.editor().map_or(0, |editor| editor.cursor_line);
        let target = match (current, forward) {
            (Some(index), true) => items.get(index + 1),
            (Some(index), false) => index.checked_sub(1).map(|index| &items[index]),
            (None, true) => items.iter().find(|item| item.line > line),
            (None, false) => items.iter().rev().find(|item| item.line < line),
        };
        if let Some(target) = target {
            return open(app, file.clone(), target);
        }
    }
    let files = comments::files_with_threads(app);
    let current = file
        .as_ref()
        .and_then(|file| files.iter().position(|other| same_file(other, file)));
    let other = match (current, forward) {
        (Some(index), true) => files.get((index + 1) % files.len()),
        (Some(index), false) => files.get((index + files.len() - 1) % files.len()),
        (None, _) => files.first(),
    }
    .filter(|other| file.as_ref().is_none_or(|file| !same_file(other, file)))
    .cloned();
    match (other, &file) {
        (Some(other), _) => {
            app.comment_peek = None;
            app.open_file(&other);
            let name = other.file_name().unwrap_or_default().to_string_lossy();
            app.notify(format!("Comments continue in {name}"));
        }
        (None, Some(file)) => {
            // One commented file: wrap around inside it.
            let items = comments::placed(app, file);
            let target = if forward { items.first() } else { items.last() };
            match target {
                Some(target) => open(app, file.clone(), target),
                None => app.notify("No comments to show"),
            }
        }
        (None, None) => app.notify("No comments to show"),
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b
        || crate::native_paths::strip_spelling_prefix(a, b)
            .is_some_and(|rest| rest.as_os_str().is_empty())
}

fn actions(peek: &Peek, item: Option<&Placed>) -> Vec<(Action, &'static str)> {
    if let Some(compose) = &peek.compose {
        let mut actions = vec![(Action::Save, "Save draft")];
        if let Event::Reply { unresolved, .. } = compose.event {
            actions.push((
                Action::Resolved,
                if unresolved {
                    "[ ] Resolved"
                } else {
                    "[x] Resolved"
                },
            ));
        }
        actions.push((
            Action::Cancel,
            if compose.discard { "Discard" } else { "Cancel" },
        ));
        return actions;
    }
    let mut actions = Vec::new();
    if let Some(item) = item.filter(|item| item.set.can_comment) {
        let thread = item.thread();
        if thread.comments.last().is_some_and(|comment| comment.draft) {
            actions.push((Action::Edit, "Edit draft"));
            actions.push((
                Action::Delete,
                if peek.delete {
                    "Really delete"
                } else {
                    "Delete draft"
                },
            ));
        } else {
            actions.push((Action::Reply, "Reply"));
            actions.push(if thread.unresolved {
                (Action::Done, "Done")
            } else {
                (Action::Reopen, "Reopen")
            });
        }
    }
    actions.extend([
        (Action::Previous, "Previous"),
        (Action::Next, "Next"),
        (Action::Close, "Close"),
    ]);
    actions
}

fn send(app: &mut App, extension: &str, event: &Event) -> bool {
    let snapshot = app.extension_editor_context_snapshot();
    match app
        .extension_manager
        .queue_comment_event(extension, event, snapshot)
    {
        Ok(()) => true,
        Err(error) => {
            app.notify_error(error);
            false
        }
    }
}

fn activate(app: &mut App, action: Action) {
    let item = app.comment_peek.as_ref().and_then(|peek| peek.placed(app));
    let Some(peek) = app.comment_peek.as_mut() else {
        return;
    };
    if !actions(peek, item.as_ref())
        .iter()
        .any(|(known, _)| *known == action)
    {
        return;
    }
    let confirmed_delete = std::mem::replace(&mut peek.delete, false);
    match action {
        Action::Close => app.comment_peek = None,
        Action::Next => go(app, true),
        Action::Previous => go(app, false),
        Action::Cancel => cancel(app),
        Action::Resolved => {
            if let Some(Compose {
                event: Event::Reply { unresolved, .. },
                ..
            }) = &mut peek.compose
            {
                *unresolved = !*unresolved;
            }
        }
        Action::Save => {
            let Some(compose) = &mut peek.compose else {
                return;
            };
            let body = compose.text.trim().to_owned();
            if body.is_empty() {
                app.notify("Write a comment first");
                return;
            }
            match &mut compose.event {
                Event::Create { text, .. }
                | Event::Reply { text, .. }
                | Event::Edit { text, .. } => {
                    *text = body;
                }
                _ => return,
            }
            let (extension, event) = (compose.extension.clone(), compose.event.clone());
            // Text stays in the view if it could not be handed over.
            if send(app, &extension, &event)
                && let Some(peek) = app.comment_peek.as_mut()
            {
                peek.compose = None;
                peek.focus = 0;
                if peek.thread.is_none() {
                    app.comment_peek = None;
                }
            }
        }
        Action::Reply | Action::Done | Action::Reopen | Action::Edit | Action::Delete => {
            let Some(item) = item else {
                return;
            };
            let thread = item.thread();
            let last = thread.comments.last().expect("threads are never empty");
            let reply = |text: &str, unresolved| Event::Reply {
                thread: thread.id.clone(),
                text: text.into(),
                unresolved,
            };
            peek.focus = 0;
            peek.scroll = usize::MAX;
            match action {
                Action::Reply => {
                    peek.compose = Some(compose(
                        &item.extension,
                        reply("", thread.unresolved),
                        String::new(),
                    ));
                }
                Action::Reopen => {
                    peek.compose = Some(compose(&item.extension, reply("", true), String::new()));
                }
                Action::Edit => {
                    let event = Event::Edit {
                        thread: thread.id.clone(),
                        comment: last.id.clone(),
                        text: String::new(),
                    };
                    peek.compose = Some(compose(&item.extension, event, last.text.clone()));
                }
                Action::Done => {
                    send(app, &item.extension, &reply("Done", false));
                }
                _ if confirmed_delete => {
                    let event = Event::Delete {
                        thread: thread.id.clone(),
                        comment: last.id.clone(),
                    };
                    send(app, &item.extension, &event);
                }
                _ => peek.delete = true,
            }
        }
    }
}

/// Unsaved text needs a second press, and a stray click never discards it.
fn cancel(app: &mut App) {
    let Some(peek) = app.comment_peek.as_mut() else {
        return;
    };
    match &mut peek.compose {
        Some(compose)
            if !compose.discard
                && compose.text.trim() != compose.original.trim()
                && !compose.text.trim().is_empty() =>
        {
            compose.discard = true;
            app.notify("Press Escape again to discard your comment");
        }
        Some(_) if peek.thread.is_some() => {
            peek.compose = None;
            peek.focus = 0;
        }
        _ => app.comment_peek = None,
    }
}

fn edit(compose: &mut Compose, code: KeyCode, modifiers: KeyModifiers, paste: Option<&str>) {
    let Compose {
        text,
        cursor,
        selection,
        history,
        discard,
        ..
    } = compose;
    let cleaned = paste.map(clean_text);
    if cleaned
        .as_ref()
        .is_some_and(|paste| text.len() + paste.len() > MAX_TEXT)
        || (text.len() >= MAX_TEXT && matches!(code, KeyCode::Char(_) | KeyCode::Enter))
    {
        return;
    }
    *discard = false;
    history.edit(
        TextInput::new(text, cursor, selection).multiline(true),
        code,
        modifiers,
        cleaned.as_deref(),
    );
}

pub(crate) fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    if !captures(app) || key.kind == KeyEventKind::Release {
        return false;
    }
    let item = app.comment_peek.as_ref().and_then(|peek| peek.placed(app));
    let Some(peek) = app.comment_peek.as_mut() else {
        return false;
    };
    let actions = actions(peek, item.as_ref());
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    if key.code == KeyCode::Esc {
        cancel(app);
        return true;
    }
    if let Some(compose) = &mut peek.compose {
        match key.code {
            KeyCode::Enter if control => activate(app, Action::Save),
            KeyCode::Char('s' | 'S') if control => activate(app, Action::Save),
            KeyCode::Char('r' | 'R') if control => activate(app, Action::Resolved),
            code => edit(compose, code, key.modifiers, None),
        }
        return true;
    }
    if key.code != KeyCode::Enter && !matches!(key.code, KeyCode::Char('x' | ' ')) {
        peek.delete = false;
    }
    match key.code {
        KeyCode::Tab | KeyCode::Right => peek.focus = (peek.focus + 1) % actions.len(),
        KeyCode::BackTab | KeyCode::Left => {
            peek.focus = (peek.focus + actions.len() - 1) % actions.len();
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            let action = actions[peek.focus.min(actions.len() - 1)].0;
            activate(app, action);
        }
        KeyCode::Down | KeyCode::Char('j') => peek.scroll = peek.scroll.saturating_add(1),
        KeyCode::Up | KeyCode::Char('k') => peek.scroll = peek.scroll.saturating_sub(1),
        KeyCode::PageDown => peek.scroll = peek.scroll.saturating_add(8),
        KeyCode::PageUp => peek.scroll = peek.scroll.saturating_sub(8),
        KeyCode::Char('r') => {
            activate(app, Action::Reply);
            activate(app, Action::Reopen);
        }
        KeyCode::Char('d') => activate(app, Action::Done),
        KeyCode::Char('e') => activate(app, Action::Edit),
        KeyCode::Char('x') => activate(app, Action::Delete),
        KeyCode::Char('n') => go(app, true),
        KeyCode::Char('p') => go(app, false),
        KeyCode::Char('q') => app.comment_peek = None,
        _ => {}
    }
    true
}

pub(crate) fn paste(app: &mut App, text: &str) {
    if let Some(compose) = app
        .comment_peek
        .as_mut()
        .and_then(|peek| peek.compose.as_mut())
    {
        edit(compose, KeyCode::Null, KeyModifiers::NONE, Some(text));
    }
}

pub(crate) fn handle_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    let point = (mouse.column, mouse.row).into();
    if captures(app) {
        (app.mouse_col, app.mouse_row) = (mouse.column, mouse.row);
        let Some(peek) = app.comment_peek.as_mut() else {
            return false;
        };
        match mouse.kind {
            MouseEventKind::ScrollDown => peek.scroll = peek.scroll.saturating_add(3),
            MouseEventKind::ScrollUp => peek.scroll = peek.scroll.saturating_sub(3),
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = peek
                    .hits
                    .iter()
                    .find(|(area, _)| area.contains(point))
                    .map(|&(_, action)| action);
                if let Some(action) = hit {
                    activate(app, action);
                } else if !peek.area.contains(point) && peek.compose.is_none() {
                    app.comment_peek = None;
                }
            }
            _ => {}
        }
        return true;
    }
    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
        && app.service_prompt.is_none()
        && !crate::ui_inline_blame::obscured(app)
        && !app.hunk_popup_active
    {
        let line = app
            .comment_maps
            .hits
            .iter()
            .find(|(area, _)| area.contains(point))
            .map(|&(_, line)| line);
        if let Some(line) = line {
            open_line(app, line);
            return true;
        }
    }
    false
}

fn clip(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let size = ch.width().unwrap_or(0);
        if used + size + 1 > width {
            break;
        }
        used += size;
        out.push(ch);
    }
    out.push('…');
    out
}

/// Below this, the message matters more than who wrote it.
const ROOM_FOR_AUTHOR: usize = 40;

fn summary(items: &[&Placed], room: usize) -> String {
    let unresolved = items.iter().any(|item| item.thread().unresolved);
    let shown = items
        .iter()
        .find(|item| item.thread().unresolved == unresolved)
        .expect("a row with comments");
    let thread = shown.thread();
    // An unsent answer must not hide the comment it answers.
    let last = thread
        .comments
        .iter()
        .rfind(|comment| !comment.draft)
        .or(thread.comments.last())
        .expect("threads are never empty");
    let first = last.text.lines().next().unwrap_or("");
    let mut text = if last.draft {
        format!("◆ Draft: {first}")
    } else if room < ROOM_FOR_AUTHOR {
        format!("◆ {first}")
    } else {
        format!("◆ {}: {first}", last.author)
    };
    let mut notes = Vec::new();
    let drafts = items.iter().flat_map(|item| &item.thread().comments);
    if !last.draft && drafts.into_iter().any(|comment| comment.draft) {
        notes.push("draft".into());
    }
    let others: usize = items
        .iter()
        .map(|item| item.thread().comments.len())
        .sum::<usize>()
        - 1;
    if others > 0 {
        notes.push(format!("+{others}"));
    }
    if !unresolved {
        notes.push("resolved".into());
    }
    if !shown.exact {
        notes.push("code changed".into());
    }
    if !notes.is_empty() {
        // Counts survive clipping because they come before the message.
        text = text.replacen('◆', &format!("◆ ({})", notes.join(", ")), 1);
    }
    text
}

/// Summaries go only into empty cells, so they never hide code, blame text
/// or anything drawn over the editor.
fn draw_summaries(f: &mut Frame, app: &mut App) {
    app.comment_maps.hits.clear();
    if app.extension_manager.comment_sets().next().is_none() || app.change_dir_active {
        return;
    }
    let sticky = app.cached_sticky_lines.len();
    let active = active_file(app);
    for group in std::iter::once(None).chain((0..app.groups.len()).map(Some)) {
        let (file, code, gutter) = match group {
            None => (active.clone(), app.code_area, app.gutter_area),
            Some(index) if index == app.active_group => continue,
            Some(index) => {
                let group = &app.groups[index];
                let file = group
                    .tabs
                    .get(group.active_tab)
                    .filter(|tab| tab.kind == TabKind::File)
                    .and_then(|tab| tab.editor.file_path.clone());
                (file, group.code_area, group.gutter_area)
            }
        };
        let (Some(file), Some(code)) = (file, code) else {
            continue;
        };
        let items = comments::placed(app, &file);
        if items.is_empty() {
            continue;
        }
        let code = code.intersection(f.area());
        let top = if group.is_none() { sticky } else { 0 };
        for row in top..usize::from(code.height) {
            let editor = match group {
                None => app.editor_mut(),
                Some(index) => {
                    let group = &mut app.groups[index];
                    let tab = group.active_tab;
                    group.tabs.get_mut(tab).map(|tab| &mut tab.editor)
                }
            };
            let Some(editor) = editor else {
                break;
            };
            let h_scroll = editor.horizontal_scroll;
            let Some((line, true)) = editor.source_line_at_screen(row) else {
                continue;
            };
            let here: Vec<_> = items.iter().filter(|item| item.line == line).collect();
            if here.is_empty() {
                continue;
            }
            let unresolved = here.iter().any(|item| item.thread().unresolved);
            let y = code.y + row as u16;
            let buffer = f.buffer_mut();
            let used = (code.left()..code.right())
                .rev()
                .find(|&x| {
                    let cell = &buffer[(x, y)];
                    // Column rulers are drawn into blank cells. Code can
                    // contain the same character, but not in their color.
                    let ruler = cell.symbol() == "│"
                        && app.rulers.iter().any(|&column| {
                            usize::from(column) == usize::from(x - code.left()) + h_scroll
                        })
                        && app.colors.ui.ruler_foreground.border(cell.bg) == Some(cell.fg);
                    !ruler && !cell.symbol().trim().is_empty()
                })
                .map_or(code.left(), |x| x + 2);
            let color = |background| {
                if unresolved {
                    app.colors.ui.warning_text_color(background)
                } else {
                    app.colors.ui.description_color(background)
                }
            };
            // The line number stays marked when a long line leaves no room.
            if let Some(gutter) = gutter {
                for x in gutter.left()..gutter.right().min(buffer.area.right()) {
                    let cell = &mut buffer[(x, y)];
                    if cell.symbol().bytes().all(|byte| byte.is_ascii_digit()) {
                        let foreground = color(cell.bg);
                        cell.set_style(
                            Style::default().fg(foreground).add_modifier(Modifier::BOLD),
                        );
                    }
                }
            }
            let room = usize::from(code.right().saturating_sub(used));
            if room < 3 {
                continue;
            }
            let text = clip(&summary(&here, room), room);
            let area = Rect::new(used, y, text.width() as u16, 1);
            let background = buffer[(used, y)].bg;
            buffer.set_stringn(used, y, &text, room, Style::default().fg(color(background)));
            if group.is_none() {
                app.comment_maps.hits.push((area, line));
            }
        }
    }
}

/// Wrapped rows of the text being written, and where its caret is.
fn compose_rows(compose: &Compose, width: usize) -> (Vec<Vec<(String, bool)>>, usize) {
    let selected = compose
        .selection
        .map(|anchor| anchor.min(compose.cursor)..anchor.max(compose.cursor));
    let mut rows: Vec<Vec<(String, bool)>> = vec![Vec::new()];
    let (mut used, mut caret_row) = (0, 0);
    for (index, ch) in compose
        .text
        .char_indices()
        .chain([(compose.text.len(), '\n')])
    {
        let caret = index == compose.cursor;
        let size = if ch == '\n' {
            1
        } else {
            ch.width().unwrap_or(0)
        };
        if used + size > width && (ch != '\n' || caret) {
            rows.push(Vec::new());
            used = 0;
        }
        if caret {
            caret_row = rows.len() - 1;
        }
        let marked = caret
            || selected
                .as_ref()
                .is_some_and(|range| range.contains(&index));
        let row = rows.last_mut().expect("at least one row");
        if ch != '\n' {
            row.push((ch.to_string(), marked));
            used += size;
        } else {
            if marked {
                row.push((" ".into(), true));
            }
            if index < compose.text.len() {
                rows.push(Vec::new());
                used = 0;
            }
        }
    }
    (rows, caret_row)
}

pub(crate) fn draw(f: &mut Frame, app: &mut App) {
    draw_summaries(f, app);
    if app.comment_peek.is_none() {
        return;
    }
    let item = app.comment_peek.as_ref().and_then(|peek| peek.placed(app));
    let active = active_file(app);
    let (Some(code), true) = (
        app.code_area.map(|area| area.intersection(f.area())),
        app.comment_peek.as_ref().is_some_and(|peek| {
            active.as_ref() == Some(&peek.file)
                // Keep text someone is writing even if its thread vanished.
                && (item.is_some() || peek.compose.is_some() || mapping(app, peek))
        }),
    ) else {
        app.comment_peek = None;
        return;
    };
    let left = app
        .gutter_area
        .map_or(code.x, |gutter| gutter.x.min(code.x));
    let width = code.right().saturating_sub(left);
    if width < 24 || code.height < 6 {
        return;
    }
    let line = item
        .as_ref()
        .map(|item| item.line)
        .or_else(|| app.comment_peek.as_ref().map(|peek| peek.line))
        .unwrap_or(0);
    let anchor = screen_row(app, line, code.height);

    let colors = app.colors;
    let bg = colors.bg_editor;
    let border = colors.ui.peek_border.border(bg).unwrap_or(colors.fg_accent);
    let normal = Style::default().bg(bg).fg(colors.fg_text);
    let muted = normal.fg(colors.ui.description_color(bg));
    let text_width = usize::from(width) - 5;
    let mut rows: Vec<Line> = Vec::new();
    if let Some(item) = &item {
        for (index, comment) in item.thread().comments.iter().enumerate() {
            if index > 0 {
                rows.push(Line::default());
            }
            let mut header = vec![Span::styled(
                comment.author.clone(),
                normal.add_modifier(Modifier::BOLD),
            )];
            if comment.draft {
                header.push(Span::styled(
                    "  Draft, only you can see it",
                    normal.fg(colors.ui.warning_text_color(bg)),
                ));
            } else {
                header.push(Span::styled(format!("  {}", comment.time), muted));
            }
            rows.push(Line::from(header));
            for line in comment.text.split('\n') {
                let style = if line.starts_with('>') { muted } else { normal };
                for row in wrap(line, text_width) {
                    rows.push(Line::styled(row, style));
                }
            }
        }
    }
    let Some(peek) = app.comment_peek.as_mut() else {
        return;
    };
    peek.line = line;
    let mut caret = None;
    if let Some(compose) = &peek.compose {
        if !rows.is_empty() {
            rows.push(Line::default());
        }
        let input = colors.ui.input_style(bg);
        let (text, row) = compose_rows(compose, text_width);
        caret = Some(rows.len() + row);
        for row in text {
            let mut line = Line::default().style(input);
            let used: usize = row.iter().map(|(text, _)| text.width()).sum();
            for (text, marked) in row {
                let style = if marked {
                    input.add_modifier(Modifier::REVERSED)
                } else {
                    input
                };
                line.push_span(Span::styled(text, style));
            }
            line.push_span(Span::styled(
                " ".repeat(text_width.saturating_sub(used)),
                input,
            ));
            rows.push(line);
        }
    }

    // Borders, the title, the buttons and the gap above them take five rows.
    let limit = usize::from(code.height * 2 / 3).max(6);
    let height = (rows.len() + 5).min(limit).min(usize::from(code.height));
    let body = height.saturating_sub(5).max(1);
    peek.max_scroll = rows.len().saturating_sub(body);
    peek.scroll = peek.scroll.min(peek.max_scroll);
    if let Some(row) = caret {
        peek.scroll = peek.scroll.clamp((row + 1).saturating_sub(body), row);
        peek.scroll = peek.scroll.min(peek.max_scroll);
    }
    let height = height as u16;
    let y = anchor
        .map_or(code.y, |row| code.y + row + 1)
        .min(code.bottom() - height);
    let area = Rect::new(left, y, width, height);
    peek.area = area;
    peek.hits.clear();

    // Move the code below the line down, as the change peek does.
    let buffer = f.buffer_mut();
    for y in (area.bottom()..code.bottom()).rev() {
        for x in area.left()..area.right() {
            let source = buffer[(x, y - height)].clone();
            buffer[(x, y)] = source;
        }
    }
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new("").style(normal), area);
    for y in [area.y, area.bottom() - 1] {
        f.render_widget(
            Paragraph::new("─".repeat(usize::from(width))).style(normal.fg(border)),
            Rect::new(area.x, y, width, 1),
        );
    }
    let label = item
        .as_ref()
        .map_or(peek.label.as_str(), |item| item.set.label.as_str());
    let state = match &item {
        None => "New comment",
        Some(item) if !item.exact => "The commented code has changed since",
        Some(item) if item.thread().line == 0 => "Comment on the whole file",
        Some(item) if item.thread().unresolved => "Unresolved",
        Some(_) => "Resolved",
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!(" {state}"), normal.add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {label}"), muted),
        ])),
        Rect::new(area.x, area.y + 1, width, 1),
    );
    for (index, row) in rows.into_iter().skip(peek.scroll).take(body).enumerate() {
        f.render_widget(
            Paragraph::new(row),
            Rect::new(area.x + 2, area.y + 2 + index as u16, width - 4, 1),
        );
    }
    if peek.max_scroll > 0 {
        let bar = crate::ui_widgets::VerticalScrollbar::new(
            area.right() - 1,
            area.y + 2,
            body as u16,
            peek.max_scroll + body,
            peek.scroll,
        );
        let (top, size) = bar.thumb();
        let thumb = colors.ui.scrollbar_colors(bg, false, false).1;
        for row in top..top + size {
            f.buffer_mut()[(area.right() - 1, area.y + 2 + row)].set_bg(thumb);
        }
    }
    let mut x = area.x + 2;
    let y = area.bottom() - 2;
    for (index, (action, label)) in actions(peek, item.as_ref()).into_iter().enumerate() {
        let size = label.width() as u16 + 4;
        if x + size >= area.right() {
            break;
        }
        let hit = Rect::new(x, y, size, 1);
        let hovered = hit.contains((app.mouse_col, app.mouse_row).into());
        let focused = peek.compose.is_none() && peek.focus == index;
        crate::ui_widgets::draw_dialog_button(
            f,
            hit,
            label,
            &colors,
            matches!(action, Action::Save | Action::Reply),
            focused || hovered,
            action == Action::Delete,
            true,
        );
        peek.hits.push((hit, action));
        x += size + 1;
    }
    if peek.compose.is_some() && x + 14 < area.right() {
        f.render_widget(
            Paragraph::new("Ctrl+S saves").style(muted),
            Rect::new(x + 1, y, area.right() - x - 2, 1),
        );
    }
}

/// A newer publication may still be waiting for its line map.
fn mapping(app: &App, peek: &Peek) -> bool {
    peek.thread.as_ref().is_some_and(|(extension, thread)| {
        app.extension_manager
            .comment_sets()
            .any(|(id, set): (&str, &Arc<CommentSet>)| {
                id == extension && set.threads.iter().any(|item| item.id == *thread)
            })
    })
}

#[cfg(test)]
#[path = "ui_comment_peek_tests.rs"]
mod tests;
