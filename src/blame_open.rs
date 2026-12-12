//! Opening a file or a comparison from Git history. The destination tab opens
//! on the click and shows its own progress, so a slow disk or connection never
//! leaves a click unanswered. The result later fills that same tab, wherever
//! it is by then, and never moves the focus. A failure stays in the tab with a
//! way to try again.
use super::*;
use crate::editor::Editor;
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    widgets::{Paragraph, Wrap},
};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

const RETRY: &str = "Try Again";

/// A blamed line, kept with the text it came from so that its position can be
/// found again in the commit's file.
#[derive(Clone)]
struct BlamedLine {
    document: PathBuf,
    revision: Option<Arc<Revision>>,
    commit: Arc<Commit>,
    git_line: usize,
    text: Rope,
    line: usize,
}

impl BlamedLine {
    fn location(&self, parent: bool) -> SnapshotLine {
        SnapshotLine {
            git_line: self.git_line,
            subrow: git_subrow(&self.text, self.line),
            parent,
        }
    }

    /// Git counts only LF line ends; add this line's offset within its Git row.
    fn line_in(&self, rope: &Rope) -> usize {
        (git_row_to_line(rope, self.git_line) + git_subrow(&self.text, self.line))
            .min(rope.len_lines().saturating_sub(1))
    }

    fn working_file(&self) -> &Path {
        self.revision
            .as_ref()
            .map_or(&self.document, |revision| &revision.working_file)
    }
}

#[derive(Clone)]
enum Request {
    Comparison(BlamedLine),
    File(BlamedLine),
    Parent(BlamedLine),
    Revision {
        revision: Arc<Revision>,
        line: usize,
        /// The text `line` belongs to, when it differs from the revision's.
        text: Option<Rope>,
    },
}

impl Request {
    fn comparison(&self) -> bool {
        matches!(self, Self::Comparison(_))
    }

    /// Commit, path in its tree, and the working file it was reached from.
    fn target(&self) -> (&str, &Path, &Path) {
        match self {
            Self::Comparison(line) | Self::File(line) => {
                (&line.commit.hash, &line.commit.path, line.working_file())
            }
            Self::Parent(line) => (
                line.commit.parent_hash.as_deref().expect("parent commit"),
                &line.commit.path,
                line.working_file(),
            ),
            Self::Revision { revision, .. } => {
                (&revision.hash, &revision.path, &revision.working_file)
            }
        }
    }

    fn details(&self) -> String {
        let (hash, date, summary) = match self {
            Self::Comparison(line) | Self::File(line) => {
                (&line.commit.hash, &line.commit.date, &line.commit.summary)
            }
            Self::Parent(line) => {
                let hash = &line.commit.hash;
                return format!(
                    "Parent of {} · {}",
                    hash.get(..7).unwrap_or(hash),
                    line.commit.summary
                );
            }
            Self::Revision { revision, .. } => {
                if revision.summary.is_empty() && revision.date.is_empty() {
                    return revision.short_hash().to_owned();
                }
                (&revision.hash, &revision.date, &revision.summary)
            }
        };
        format!("{} · {date} · {summary}", hash.get(..7).unwrap_or(hash))
    }

    /// Where the file will probably be. This only labels the loading tab; the
    /// result brings the exact path.
    fn file(&self, app: &App) -> PathBuf {
        match self {
            Self::Revision { revision, .. } => revision.file_path(),
            Self::Comparison(line) | Self::File(line) | Self::Parent(line) => {
                let path = &line.commit.path;
                if let Some(remote) = &app.remote_workspace {
                    remote.view_root.join(path)
                } else if let Some(revision) = &line.revision {
                    revision.workdir.join(path)
                } else {
                    line.document
                        .with_file_name(path.file_name().unwrap_or_default())
                }
            }
        }
    }

    fn shown_by(&self, app: &App, tab: &Tab) -> bool {
        let same = |(hash, path, working_file): (&str, &Path, &Path)| {
            let target = self.target();
            // The parent can carry the same working file under its pre-rename path.
            hash == target.0
                && (path == target.1 || matches!(self, Self::Parent(_)))
                && App::same_open_path(working_file, target.2)
        };
        if let Some(opening) = &tab.editor.blame.opening {
            return opening.request.comparison() == self.comparison()
                && same(opening.request.target());
        }
        let revision = if self.comparison() {
            app.diff_tabs
                .blame_files_for_tab(tab)
                .map(|(_, revision)| revision)
        } else {
            tab.editor
                .blame
                .revision
                .as_ref()
                .filter(|_| tab.kind == TabKind::GitRevision)
        };
        revision
            .is_some_and(|revision| same((&revision.hash, &revision.path, &revision.working_file)))
    }
}

/// The state of a tab that is still waiting for its contents.
pub(crate) struct Opening {
    request: Request,
    /// Rejects results that belong to an interrupted or repeated attempt.
    attempt: u64,
    error: Option<String>,
    pub(crate) file: PathBuf,
    pub(crate) retry: Option<Rect>,
}

impl Opening {
    pub(crate) fn comparison(&self) -> bool {
        self.request.comparison()
    }

    /// A copied tab cannot share the original's running reader. It offers to
    /// read the file itself instead.
    pub(crate) fn copy(&self, mut editor: Editor) -> Editor {
        editor.read_only = true;
        editor.suggested_file_name = Some(self.file_name());
        editor.blame.opening = Some(Box::new(Self {
            request: self.request.clone(),
            attempt: 0,
            error: Some("This tab was copied before the file was ready.".into()),
            file: self.file.clone(),
            retry: None,
        }));
        editor
    }

    fn file_name(&self) -> String {
        crate::remote::workspace::display_name(&self.file).unwrap_or_else(|| {
            self.file
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
    }
}

/// A revision tab keeps the same title while loading and once it is ready.
pub(crate) fn tab_title(tab: &Tab) -> Option<String> {
    if tab.kind != TabKind::GitRevision {
        return None;
    }
    let view = &tab.editor.blame;
    if let Some(revision) = &view.revision {
        return Some(revision.tab_title());
    }
    let opening = view.opening.as_ref()?;
    let hash = opening.request.target().0;
    Some(format!(
        "{} @ {}",
        opening.file_name(),
        hash.get(..7).unwrap_or(hash)
    ))
}

fn blamed_line(app: &App, line: usize) -> Option<BlamedLine> {
    let editor = app.editor()?;
    let document = cached(app, editor)?;
    let Line::Committed(commit) = document.lines.get(line)? else {
        return None;
    };
    Some(BlamedLine {
        document: document.path.clone(),
        revision: document.revision.clone(),
        commit: commit.clone(),
        git_line: document
            .commit_lines
            .get(line)
            .copied()
            .flatten()
            .unwrap_or(0),
        text: editor.rope.clone(),
        line,
    })
}

pub(crate) fn open_previous(app: &mut App, line: usize) {
    if let Some(line) = blamed_line(app, line) {
        open(app, Request::Comparison(line));
    }
}

pub(crate) fn open_line_file(app: &mut App, line: usize) {
    if let Some(line) = blamed_line(app, line).filter(|line| {
        !line
            .revision
            .as_ref()
            .is_some_and(|revision| revision.matches_commit_file(&line.commit))
    }) {
        open(app, Request::File(line));
    }
}

pub(crate) fn open_parent_file(app: &mut App, line: usize) {
    if let Some(line) = blamed_line(app, line).filter(|line| line.commit.parent_hash.is_some()) {
        open(app, Request::Parent(line));
    }
}

/// Commit details already knows the exact tree path on each side of the
/// change. Opening it does not depend on a blame line or an active editor.
pub(crate) fn open_commit_file(
    app: &mut App,
    workdir: PathBuf,
    hash: String,
    path: PathBuf,
    working_file: PathBuf,
) {
    let revision = Arc::new(Revision {
        syntax_path: workdir
            .join(".git")
            .join("vtcode-history")
            .join(&hash)
            .join(&path),
        workdir,
        path,
        working_file,
        hash,
        date: String::new(),
        summary: String::new(),
    });
    open(
        app,
        Request::Revision {
            revision,
            line: 0,
            text: None,
        },
    );
}

pub(crate) fn open_revision(app: &mut App, revision: Arc<Revision>, map_source: bool) {
    if let Some(editor) = app.editor() {
        let request = Request::Revision {
            revision,
            line: editor.cursor_line,
            text: map_source.then(|| editor.rope.clone()),
        };
        open(app, request);
    }
}

fn open(app: &mut App, request: Request) {
    if let Some((navigation_id, attempt)) = reserve_tab(app, &request) {
        start(app, navigation_id, attempt, request);
    }
}

/// Focus the request's tab now. Returns its identity if it needs contents.
fn reserve_tab(app: &mut App, request: &Request) -> Option<(u64, u64)> {
    if !app.source_control_enabled {
        return None;
    }
    app.push_nav_history();
    let existing = app.tabs.iter().position(|tab| request.shown_by(app, tab));
    if let Some(index) = existing {
        app.active_tab = index;
        app.sync_diff_tab();
        if !request.comparison() {
            app.clear_diff_state();
        }
    } else {
        let file = request.file(app);
        app.suspend_diff_tab();
        app.clear_diff_state();
        let mut editor = app.new_editor();
        // No file path: reading the working file must never fill this tab.
        editor.bg_loading = true;
        editor.read_only = true;
        let opening = Opening {
            request: request.clone(),
            attempt: 0,
            error: None,
            file,
            retry: None,
        };
        editor.suggested_file_name = Some(opening.file_name());
        editor.blame.opening = Some(Box::new(opening));
        if request.comparison() {
            app.open_loading_comparison(editor);
        } else {
            let mut tab = Tab::new_file(editor);
            tab.kind = TabKind::GitRevision;
            app.active_tab = app.insert_tab_after_active(tab);
        }
    }
    app.active_pane = crate::app::ActivePane::Editor;
    app.terminal_panel_focused = false;
    app.touch_tab_mru(app.active_tab);
    app.tab_scroll_manual_anchor = None;
    app.ensure_active_tab_visible();
    let editor = &mut app.tabs[app.active_tab].editor;
    let navigation_id = editor.navigation_id;
    if existing.is_none() {
        return Some((navigation_id, 0));
    }
    if let Some(opening) = &mut editor.blame.opening {
        // Asking again while it is loading changes nothing; after a failure it
        // tries again.
        let failed = opening.error.is_some();
        if failed {
            opening.request = request.clone();
        }
        return failed.then(|| restart(editor)).flatten();
    }
    show_line(app, request);
    None
}

/// Show the requested line in a tab that is already loaded.
fn show_line(app: &mut App, request: &Request) {
    let Some(editor) = app.editor_mut() else {
        return;
    };
    match request {
        Request::Comparison(source) | Request::File(source) => {
            editor.set_cursor(source.line_in(&editor.rope), 0);
        }
        Request::Revision {
            line, text: None, ..
        } => {
            editor.set_cursor((*line).min(editor.rope.len_lines().saturating_sub(1)), 0);
        }
        Request::Parent(BlamedLine { line, text, .. })
        | Request::Revision {
            line,
            text: Some(text),
            ..
        } => {
            let (navigation_id, cursor) = (
                editor.navigation_id,
                (editor.cursor_line, editor.cursor_col),
            );
            let (text, target, line) = (text.clone(), editor.rope.clone(), *line);
            // A working copy can have unrelated edits in the very same hunk.
            // Only diff it directly when it is the blamed revision itself.
            let lookup = match request {
                Request::Parent(source)
                    if !source
                        .revision
                        .as_ref()
                        .is_some_and(|revision| revision.matches_commit_file(&source.commit)) =>
                {
                    editor
                        .blame
                        .revision
                        .clone()
                        .map(|revision| (source.clone(), revision))
                }
                _ => None,
            };
            let limit = app.large_file_threshold_mb.saturating_mul(1024 * 1024);
            let remote = app.remote_workspace.clone();
            let sender = app.source_control_sender();
            app.background.spawn("blame-line", move || {
                let mapped = lookup.and_then(|(source, revision)| {
                    let location = source.location(true);
                    match remote {
                        Some(remote) => remote
                            .blame_parent_line(&revision, &source.commit, location, limit)
                            .ok(),
                        None => parent_line(&revision, &source.commit, location, limit).ok(),
                    }
                });
                let line = mapped.unwrap_or_else(|| map_line(&text, &target, line));
                let _ = sender.send(BackgroundResult::BlameLine {
                    navigation_id,
                    cursor,
                    line,
                });
            });
        }
    }
}

/// A caret moved in the meantime is the user's and stays where it is.
pub(crate) fn finish_line(
    app: &mut App,
    navigation_id: u64,
    cursor: (usize, usize),
    line: usize,
) -> bool {
    let Some(editor) = app.editor_mut().filter(|editor| {
        editor.navigation_id == navigation_id && (editor.cursor_line, editor.cursor_col) == cursor
    }) else {
        return false;
    };
    editor.set_cursor(line, 0);
    true
}

fn start(app: &mut App, navigation_id: u64, attempt: u64, request: Request) {
    let limit = app.large_file_threshold_mb.saturating_mul(1024 * 1024);
    let sender = app.source_control_sender();
    let remote = app.remote_workspace.clone();
    let algorithm = app.diff_algorithm;
    app.background.spawn("blame-open", move || {
        if sender.is_cancelled() {
            return;
        }
        let result = match request {
            Request::Comparison(source) => {
                let revision = source.revision.as_deref();
                let result = match remote {
                    Some(remote) => remote
                        .blame_history(
                            &source.document,
                            &source.commit,
                            source.git_line,
                            limit,
                            revision,
                            algorithm,
                        )
                        .map_err(|error| error.to_string()),
                    None => prepare_history_at(
                        source.document.clone(),
                        &source.commit,
                        source.git_line,
                        limit,
                        revision,
                        algorithm,
                    ),
                }
                .map(|mut history| {
                    history.line = source.line_in(&history.contents);
                    history
                });
                BackgroundResult::BlameHistory {
                    navigation_id,
                    attempt,
                    result,
                }
            }
            Request::File(ref source) | Request::Parent(ref source) => {
                let line = source.location(matches!(request, Request::Parent(_)));
                let result = match remote {
                    Some(remote) => remote
                        .blame_line_snapshot(
                            &source.document,
                            &source.commit,
                            source.revision.as_deref(),
                            line,
                            limit,
                        )
                        .map_err(|error| error.to_string()),
                    None => prepare_line_snapshot(
                        &source.document,
                        &source.commit,
                        source.revision.as_deref(),
                        line,
                        limit,
                        Some(sender.cancellation()),
                    ),
                };
                BackgroundResult::BlameSnapshot {
                    navigation_id,
                    attempt,
                    result,
                }
            }
            Request::Revision {
                revision,
                line,
                text,
            } => BackgroundResult::BlameSnapshot {
                navigation_id,
                attempt,
                result: match remote {
                    Some(remote) => remote
                        .blame_snapshot(&revision, line, limit)
                        .map_err(|error| error.to_string()),
                    None => prepare_snapshot_cancellable(
                        revision,
                        line,
                        limit,
                        Some(sender.cancellation()),
                    ),
                }
                .map(|mut snapshot| {
                    if let Some(text) = &text {
                        snapshot.line = map_line(text, &snapshot.document.rope, line);
                    }
                    snapshot
                }),
            },
        };
        let _ = sender.send(result);
    });
}

fn waiting_tab(app: &mut App, navigation_id: u64, attempt: u64) -> Option<&mut Tab> {
    app.tabs
        .iter_mut()
        .chain(app.groups.iter_mut().flat_map(|group| &mut group.tabs))
        .find(|tab| {
            tab.editor.navigation_id == navigation_id
                && tab
                    .editor
                    .blame
                    .opening
                    .as_ref()
                    .is_some_and(|opening| opening.attempt == attempt && opening.error.is_none())
        })
}

/// Give the waiting tab its text. It keeps its identity, so its place in the
/// tab order, its group and the navigation history all still apply.
fn fill_tab(app: &mut App, navigation_id: u64, attempt: u64, mut editor: Editor) -> Option<&Tab> {
    let tab = waiting_tab(app, navigation_id, attempt)?;
    editor.navigation_id = navigation_id;
    editor.content_version = tab.editor.content_version.wrapping_add(1);
    tab.editor = editor;
    Some(tab)
}

fn snapshot_editor(app: &App, path: PathBuf, language: Option<String>, rope: Rope) -> Editor {
    let mut editor = app.new_editor();
    editor.language_override = language;
    editor.file_path = Some(path);
    editor.file_size = rope.len_bytes() as u64;
    editor.rope = rope;
    editor.saved_rope = Some(editor.rope.clone());
    editor.read_only = true;
    editor.modified = false;
    editor.syntax_dirty_from = Some(0);
    editor.syntax_dirty_through = Some(editor.rope.len_lines());
    editor
}

fn fail(app: &mut App, navigation_id: u64, attempt: u64, message: String) {
    let Some(tab) = waiting_tab(app, navigation_id, attempt) else {
        return;
    };
    tab.editor.bg_loading = false;
    let opening = tab.editor.blame.opening.as_mut().unwrap();
    let notice = format!("Could not open {}: {message}", opening.file_name());
    opening.error = Some(message);
    // The tab shows its own error. Say it elsewhere only if it is not in view.
    if !app
        .editor()
        .is_some_and(|editor| editor.navigation_id == navigation_id)
    {
        app.notify_error(notice);
    }
}

pub(crate) fn finish_snapshot(
    app: &mut App,
    navigation_id: u64,
    attempt: u64,
    result: Result<Snapshot, String>,
) -> bool {
    if waiting_tab(app, navigation_id, attempt).is_none() {
        return false;
    }
    let snapshot = match result {
        Ok(snapshot) => snapshot,
        Err(message) => {
            fail(app, navigation_id, attempt, message);
            return true;
        }
    };
    let path = snapshot.revision.file_path();
    let language = app
        .language_override_for_path(&path)
        .or_else(|| app.language_override_for_path(&snapshot.revision.working_file));
    let mut editor = snapshot_editor(app, path, language, snapshot.document.rope.clone());
    editor.blame.enabled = snapshot.document.notice.is_none();
    editor.blame.revision = Some(snapshot.revision);
    editor.blame.previous_revision = snapshot.previous_revision;
    editor.blame.previous_notice = snapshot.previous_notice;
    editor.set_cursor(snapshot.line, 0);
    if fill_tab(app, navigation_id, attempt, editor).is_some() {
        app.blame_documents.insert(navigation_id, snapshot.document);
    }
    true
}

pub(crate) fn finish_history(
    app: &mut App,
    navigation_id: u64,
    attempt: u64,
    result: Result<History, String>,
) -> bool {
    if waiting_tab(app, navigation_id, attempt).is_none() {
        return false;
    }
    let history = match result {
        Ok(history) => history,
        Err(message) => {
            fail(app, navigation_id, attempt, message);
            return true;
        }
    };
    let mut editor = snapshot_editor(
        app,
        history.file_path.clone(),
        app.language_override_for_path(&history.file_path),
        history.contents.clone(),
    );
    editor.set_cursor(history.line, 0);
    editor.set_git_line_status(history.diff.target_line_markers.clone());
    if let Some(tab) = fill_tab(app, navigation_id, attempt, editor)
        && let TabKind::Diff(id) = tab.kind
    {
        let version = tab.editor.content_version;
        let name = tab.editor.file_display_name().into_owned();
        app.install_blame_comparison(id, version, &name, history);
    }
    true
}

/// Cancelled Git readers never report back. Say so in their tabs instead of
/// leaving them loading forever.
pub(crate) fn interrupt(app: &mut App) {
    for tab in app
        .tabs
        .iter_mut()
        .chain(app.groups.iter_mut().flat_map(|group| &mut group.tabs))
    {
        if let Some(opening) = &mut tab.editor.blame.opening
            && opening.error.is_none()
        {
            opening.error = Some("Reading Git history was interrupted.".into());
            tab.editor.bg_loading = false;
        }
    }
}

fn restart(editor: &mut Editor) -> Option<(u64, u64)> {
    let opening = editor.blame.opening.as_mut()?;
    opening.error = None;
    opening.retry = None;
    opening.attempt += 1;
    let attempt = opening.attempt;
    editor.bg_loading = true;
    Some((editor.navigation_id, attempt))
}

/// Try a failed tab again. Returns false if the active tab has not failed.
pub(crate) fn retry(app: &mut App) -> bool {
    let Some(request) = app
        .editor()
        .and_then(|editor| editor.blame.opening.as_ref())
        .filter(|opening| opening.error.is_some())
        .map(|opening| opening.request.clone())
    else {
        return false;
    };
    if !app.source_control_enabled {
        app.notify("Source Control is off. Turn it on to read Git history.");
    } else if let Some((navigation_id, attempt)) = app.editor_mut().and_then(restart) {
        start(app, navigation_id, attempt, request);
    }
    true
}

/// Draw the loading or failed state. Returns false for every other tab.
pub(crate) fn draw(f: &mut Frame, app: &mut App, area: Rect) -> bool {
    let Some(opening) = app
        .editor()
        .and_then(|editor| editor.blame.opening.as_ref())
    else {
        return false;
    };
    let name = opening.file_name();
    let error = opening
        .error
        .as_deref()
        .map(|error| crate::ui_workspaces::escaped(error).into_owned());
    let title = match (&error, opening.comparison()) {
        (None, false) => format!("Opening {name}…"),
        (None, true) => format!("Comparing {name} with its previous version…"),
        (Some(_), false) => format!("Could not open {name}"),
        (Some(_), true) => format!("Could not compare {name}"),
    };
    let details = opening.request.details();
    crate::ui_loading::clear_editor(f, app, area);
    let area = area.intersection(f.area());
    let mut retry = None;
    if !area.is_empty() {
        let width = area.width.saturating_sub(2).clamp(1, 76);
        let x = area.x + (area.width - width) / 2;
        let background = app.colors.bg_editor;
        let text = Style::default().bg(background).fg(app.colors.fg_text);
        let muted = text.fg(app.colors.ui.description_color(background));
        let (message, style) = match &error {
            Some(error) => (
                error.as_str(),
                text.fg(app.colors.ui.error_text_color(background)),
            ),
            None => ("You can switch tabs while this loads.", muted),
        };
        // The title, then the button, matter most in a very short pane.
        let button = u16::from(error.is_some() && area.height > 1);
        let mut spare = area.height - 1 - button;
        let mut take = |rows: u16| {
            let rows = rows.min(spare);
            spare -= rows;
            rows
        };
        let details_height = take(1);
        let message_height = take(crate::ui_modal::wrapped_height(message, width).max(1));
        let message_gap = take(1);
        let button_gap = take(button);
        let height = 1 + details_height + message_gap + message_height + button_gap + button;
        let mut y = area.y + (area.height - height) / 2;

        let title = crate::ui_pickers::truncate_to_width(&title, usize::from(width));
        let title_width = (title.width() as u16).clamp(1, width);
        let title_area = Rect::new(area.x + (area.width - title_width) / 2, y, title_width, 1);
        f.render_widget(
            Paragraph::new(title).style(text.add_modifier(Modifier::BOLD)),
            title_area,
        );
        y += 1;
        f.render_widget(
            Paragraph::new(crate::ui_pickers::truncate_to_width(
                &details,
                usize::from(width),
            ))
            .style(muted)
            .alignment(Alignment::Center),
            Rect::new(x, y, width, details_height),
        );
        y += details_height + message_gap;
        f.render_widget(
            Paragraph::new(message)
                .style(style)
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true }),
            Rect::new(x, y, width, message_height),
        );
        y += message_height + button_gap;
        if error.is_none() {
            crate::ui_loading::draw_header(f, app, title_area);
        } else if button > 0 {
            let button_width = (RETRY.width() as u16 + 4).min(area.width);
            let button = Rect::new(area.x + (area.width - button_width) / 2, y, button_width, 1);
            let hovered = button.contains((app.mouse_col, app.mouse_row).into());
            f.render_widget(
                Paragraph::new(RETRY).alignment(Alignment::Center).style(
                    crate::ui_widgets::filled_button_style(
                        &app.colors,
                        background,
                        true,
                        hovered,
                        app.source_control_enabled,
                    ),
                ),
                button,
            );
            retry = Some(button);
        }
    }
    if let Some(opening) = app
        .editor_mut()
        .and_then(|editor| editor.blame.opening.as_mut())
    {
        opening.retry = retry;
    }
    true
}

#[cfg(test)]
impl App {
    /// Install a prepared snapshot without a worker.
    pub(crate) fn open_blame_file(&mut self, snapshot: Snapshot) {
        let request = Request::Revision {
            revision: snapshot.revision.clone(),
            line: snapshot.line,
            text: None,
        };
        if let Some((navigation_id, attempt)) = reserve_tab(self, &request) {
            finish_snapshot(self, navigation_id, attempt, Ok(snapshot));
        }
    }

    /// Install a prepared comparison without a worker.
    pub(crate) fn open_blame_history(&mut self, history: History) {
        let request = Request::Comparison(BlamedLine {
            document: history.file_path.clone(),
            revision: None,
            commit: Arc::new(Commit {
                hash: history.hash.clone(),
                parent_hash: None,
                author: String::new(),
                email: String::new(),
                age: String::new(),
                date: history.revision.date.clone(),
                committed_at: String::new(),
                summary: history.summary.clone(),
                path: history.revision.path.clone(),
                message: String::new(),
            }),
            git_line: history.line,
            text: history.contents.clone(),
            line: 0,
        });
        if let Some((navigation_id, attempt)) = reserve_tab(self, &request) {
            finish_history(self, navigation_id, attempt, Ok(history));
        }
    }
}
