//! Resolve unclassified links off the input thread. One active request, one
//! retiring request and one replaceable destination bound rapid clicks. The
//! replacement can start without waiting another SSH round trip for cancellation.
use crate::app::{ActivePane, App, SidebarView, TabDropZone, TabKind};
use crate::background::{BackgroundResult, CancellationToken};
use crate::remote::workspace::{Location, Workspace};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Chat,
    Markdown,
    EditorLink { file_only: bool },
    FileCommand,
    CommitDetails,
    PathDialog,
    Terminal,
    Vim(VimLocation),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum VimLocation {
    Open(Option<TabDropZone>),
    ChangeDirectory,
}

impl Source {
    pub(crate) fn requires_file(self) -> bool {
        matches!(
            self,
            Self::FileCommand | Self::CommitDetails | Self::EditorLink { file_only: true }
        )
    }
}

type Caret = (u64, usize, usize, Option<(usize, usize)>, usize);

pub(crate) struct Origin {
    path_dialog: bool,
    desk: u64,
    group: usize,
    pane: ActivePane,
    editor: Option<u64>,
    commit_generation: Option<u64>,
    caret: Option<Caret>,
    explorer: Option<PathBuf>,
    chat: Option<(
        u64,
        Option<vtcode::acp::protocol::SessionId>,
        u64,
        usize,
        usize,
        Option<usize>,
    )>,
    overlays: [bool; 5],
    terminal: Option<u64>,
}
impl Origin {
    pub(crate) fn capture(app: &App, source: Source) -> Self {
        Self {
            path_dialog: source == Source::PathDialog,
            desk: app.desks.active,
            group: app.active_group,
            pane: app.active_pane,
            editor: app
                .tabs
                .get(app.active_tab)
                .map(|tab| tab.editor.navigation_id),
            commit_generation: (source == Source::CommitDetails)
                .then_some(app.commit_details.generation),
            caret: Self::caret(app),
            explorer: (app.active_pane == ActivePane::Explorer)
                .then(|| {
                    app.explorer
                        .entries
                        .get(app.explorer.selected)
                        .map(|entry| entry.path.clone())
                })
                .flatten(),
            chat: (source == Source::Chat).then(|| {
                (
                    app.chat.active_agent,
                    app.chat.selected.clone(),
                    app.chat.input_history.revision(),
                    app.chat.input.len(),
                    app.chat.cursor,
                    app.chat.anchor,
                )
            }),
            overlays: Self::overlays(app),
            terminal: (source == Source::Terminal)
                .then(|| {
                    app.focused_terminal_index()
                        .map(|index| app.terminals[index].find.id)
                })
                .flatten(),
        }
    }
    fn caret(app: &App) -> Option<Caret> {
        (app.active_pane == ActivePane::Editor)
            .then(|| app.editor())
            .flatten()
            .map(|editor| {
                (
                    editor.content_version,
                    editor.cursor_line,
                    editor.cursor_col,
                    editor.selection_anchor,
                    editor.scroll_offset,
                )
            })
    }
    fn overlays(app: &App) -> [bool; 5] {
        [
            app.palette.active,
            app.quick_open_active,
            app.goto_line_active,
            app.save_as_active,
            app.menu_active,
        ]
    }
    pub(crate) fn matches(&self, app: &App) -> bool {
        // The inspector replaces its editor when a file preview loads.
        let same_editor = if let Some(generation) = self.commit_generation {
            generation == app.commit_details.generation && crate::ui_commit_details::focused(app)
        } else {
            self.editor
                == app
                    .tabs
                    .get(app.active_tab)
                    .map(|tab| tab.editor.navigation_id)
                // A path prompt owns the input while background loads or formatting
                // can still update the editor and Explorer behind it.
                && (self.path_dialog || self.caret == Self::caret(app))
        };
        self.desk == app.desks.active
            && self.group == app.active_group
            && self.pane == app.active_pane
            && same_editor
            && self.terminal.is_none_or(|id| {
                app.focused_terminal_index()
                    .is_some_and(|index| app.terminals[index].find.id == id)
            })
            && Self::overlays(app)
                .iter()
                .zip(self.overlays)
                .all(|(now, before)| !*now || before)
            && (self.path_dialog
                || self.pane != ActivePane::Explorer
                || self.explorer.as_ref()
                    == app
                        .explorer
                        .entries
                        .get(app.explorer.selected)
                        .map(|entry| &entry.path))
            && self
                .chat
                .as_ref()
                .is_none_or(|(agent, session, revision, len, cursor, anchor)| {
                    *agent == app.chat.active_agent
                        && *session == app.chat.selected
                        && *revision == app.chat.input_history.revision()
                        && *len == app.chat.input.len()
                        && *cursor == app.chat.cursor
                        && *anchor == app.chat.anchor
                })
    }
}

struct Request {
    id: u64,
    generation: u64,
    // Local paths share cancellation and focus validation with SSH.
    workspace: Option<Workspace>,
    root: PathBuf,
    path: PathBuf,
    fallback: VecDeque<PathBuf>,
    line: Option<u32>,
    column: u32,
    source: Source,
    origin: Origin,
    status: String,
    previous_status: String,
}

#[derive(Default)]
pub(crate) struct State {
    next: u64,
    pending: Option<Request>,
    running: Option<(u64, CancellationToken)>,
    retiring: Option<(u64, CancellationToken)>,
}
impl Drop for State {
    fn drop(&mut self) {
        if let Some((_, cancel)) = &self.running {
            cancel.cancel();
        }
        if let Some((_, cancel)) = &self.retiring {
            cancel.cancel();
        }
    }
}

impl App {
    pub(crate) fn file_browser_open_pending(&self) -> bool {
        self.remote_navigation
            .pending
            .as_ref()
            .is_some_and(|request| request.source == Source::PathDialog)
    }

    pub(crate) fn cancel_remote_terminal_location(&mut self) {
        self.cancel_terminal_directory_reveal();
        if self
            .remote_navigation
            .pending
            .as_ref()
            .is_some_and(|request| request.source == Source::Terminal)
        {
            self.cancel_remote_location();
        }
    }

    pub(crate) fn cancel_remote_location(&mut self) {
        self.cancel_terminal_directory_reveal();
        if let Some((_, cancel)) = &self.remote_navigation.running {
            cancel.cancel();
        }
        if let Some((_, cancel)) = &self.remote_navigation.retiring {
            cancel.cancel();
        }
        if let Some(request) = self.remote_navigation.pending.take() {
            if self.status_message == request.status {
                self.status_message = request.previous_status;
            }
        }
    }

    /// Borrowed comparisons only; recording cursor motion must not clone draft
    /// text, decode URIs, or issue a cancellation RPC on every frame.
    pub(crate) fn cancel_stale_remote_location(&mut self) {
        self.cancel_stale_terminal_directory_reveal();
        if self
            .remote_navigation
            .pending
            .as_ref()
            .is_some_and(|request| !request.origin.matches(self))
        {
            self.cancel_remote_location();
        }
    }

    pub(crate) fn open_remote_location(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        source: Source,
    ) {
        self.open_remote_location_at(path, line, 0, source);
    }

    pub(crate) fn open_remote_location_at(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        column: u32,
        source: Source,
    ) {
        if self.remote_workspace.is_some() {
            self.open_location_at(path, line, column, source, VecDeque::new());
        }
    }

    pub(crate) fn open_terminal_location_at(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        column: u32,
    ) {
        self.open_location_at(path, line, column, Source::Terminal, VecDeque::new());
    }

    pub(crate) fn open_editor_paths(
        &mut self,
        mut paths: VecDeque<PathBuf>,
        line: Option<u32>,
        column: u32,
        file_only: bool,
    ) {
        if let Some(path) = paths.pop_front() {
            self.open_location_at(path, line, column, Source::EditorLink { file_only }, paths);
        }
    }

    pub(crate) fn open_path_dialog_location(&mut self, path: PathBuf) {
        if !self.file_browser_active() || self.file_browser_open_pending() {
            return;
        }
        self.folder_browser.error = None;
        self.open_location_at(path, None, 0, Source::PathDialog, VecDeque::new());
    }

    pub(crate) fn open_commit_file_location(&mut self, path: PathBuf) {
        self.open_location_at(path, None, 0, Source::CommitDetails, VecDeque::new());
    }

    fn open_location_at(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        column: u32,
        source: Source,
        fallback: VecDeque<PathBuf>,
    ) {
        self.cancel_remote_location();
        let workspace = self.remote_workspace.clone();
        let remote_key = crate::remote::workspace::is_view_key(&path);
        let local_source =
            matches!(source, Source::PathDialog | Source::EditorLink { .. }) && !remote_key;
        if !local_source
            && ((remote_key && workspace.is_none())
                || workspace
                    .as_ref()
                    .is_some_and(|workspace| workspace.remote_path(&path).is_err()))
        {
            self.remote_location_error(
                source,
                "This path belongs to a different remote workspace.".into(),
            );
            return;
        }
        if path == self.explorer.root && !matches!(source, Source::EditorLink { file_only: true }) {
            if let Source::Vim(action) = source {
                return match action {
                    VimLocation::Open(split) => crate::vim::directory::open(self, path, split),
                    VimLocation::ChangeDirectory => crate::vim::app_host::set_vim_cwd(self, path),
                };
            }
            if source == Source::PathDialog {
                self.navigate_folder_browser(path);
                return;
            }
            if source == Source::FileCommand {
                self.remote_location_error(
                    source,
                    "Choose a file, not the workspace folder".into(),
                );
                return;
            }
            if source == Source::Terminal {
                self.reveal_terminal_directory(&path);
            } else {
                self.reveal_remote_directory(&path);
            }
            self.hide_chat_after_remote_location(source);
            return;
        }
        // Live buffers take precedence over stale explorer entries, including
        // unsaved buffers and views in inactive desks. Do not reload their text.
        let live = self
            .tabs
            .iter()
            .chain(self.groups.iter().flat_map(|group| &group.tabs))
            .any(|tab| {
                tab.kind == TabKind::File
                    && !tab.editor.load_failed
                    && tab
                        .editor
                        .file_path
                        .as_deref()
                        .is_some_and(|other| Self::same_open_path(other, &path))
            });
        if live && source != Source::Vim(VimLocation::ChangeDirectory) {
            if let Source::Vim(VimLocation::Open(split)) = source {
                self.push_nav_history();
                self.open_file_from_current_group(&path, split, None);
                return;
            }
            if source == Source::PathDialog {
                self.folder_browser_action(crate::folder_browser::Action::Close);
            }
            if matches!(source, Source::EditorLink { .. }) {
                self.push_nav_history();
            }
            self.open_file(&path);
            self.finish_location_open(&path, line, column, source);
            self.hide_chat_after_remote_location(source);
            return;
        }
        self.remote_navigation.next = self.remote_navigation.next.wrapping_add(1);
        let status = format!("Opening: {}...", self.display_path_label(&path));
        let request = Request {
            id: self.remote_navigation.next,
            generation: self.workspace_generation,
            workspace,
            root: self.explorer.root.clone(),
            path,
            fallback,
            line,
            column,
            source,
            origin: Origin::capture(self, source),
            status: status.clone(),
            previous_status: std::mem::replace(&mut self.status_message, status),
        };
        self.remote_navigation.pending = Some(request);
        self.start_remote_location();
    }

    fn start_remote_location(&mut self) {
        self.cancel_stale_remote_location();
        let Some(request) = &self.remote_navigation.pending else {
            return;
        };
        if let Some((running, _)) = &self.remote_navigation.running {
            if *running == request.id || self.remote_navigation.retiring.is_some() {
                return;
            }
            self.remote_navigation.retiring = self.remote_navigation.running.take();
        }
        let request = self.remote_navigation.pending.as_ref().unwrap();
        let (id, workspace, path, root, source) = (
            request.id,
            request
                .workspace
                .clone()
                .filter(|_| crate::remote::workspace::is_view_key(&request.path)),
            request.path.clone(),
            request.root.clone(),
            request.source,
        );
        let limit = self.open_size_limit(&path);
        let sender = self.background.sender.clone();
        let cancel = self
            .background
            .spawn_cancellable("remote-location", move |cancel| {
                let progress_sender = sender.clone();
                let progress = crate::remote::text::throttled_progress(move |completed, total| {
                    let _ = progress_sender.send(BackgroundResult::RemoteLocationProgress {
                        id,
                        completed,
                        total,
                    });
                });
                let result = match workspace {
                    Some(workspace) if source == Source::Vim(VimLocation::ChangeDirectory) => {
                        workspace
                            .remote_path(&path)
                            .and_then(|remote_path| workspace.list(&remote_path))
                            .map(|_| Location::Directory(path))
                    }
                    Some(workspace) => workspace.open_location(
                        &path,
                        limit,
                        &cancel,
                        matches!(
                            source,
                            Source::PathDialog
                                | Source::EditorLink { file_only: true }
                                | Source::Vim(_)
                        ),
                        progress,
                    ),
                    None => crate::app_terminal_links::open_local_location(
                        &path, &root, limit, &cancel, source,
                    ),
                };
                // A cancelled large result is freed here, never on the input thread.
                let result = if cancel.is_cancelled() {
                    drop(result);
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "File open cancelled",
                    ))
                } else {
                    result
                };
                let _ = sender.send(BackgroundResult::RemoteLocationResolved { id, result });
            });
        self.remote_navigation.running = Some((id, cancel));
    }

    pub(crate) fn apply_remote_location(
        &mut self,
        id: u64,
        result: std::io::Result<Location>,
    ) -> bool {
        if self
            .remote_navigation
            .retiring
            .as_ref()
            .is_some_and(|(retiring, _)| *retiring == id)
        {
            self.remote_navigation.retiring = None;
            self.discard_remote_location(result);
            self.start_remote_location();
            return false;
        }
        if !self
            .remote_navigation
            .running
            .as_ref()
            .is_some_and(|(running, _)| *running == id)
        {
            self.discard_remote_location(result);
            return false;
        }
        self.remote_navigation.running = None;
        if !self
            .remote_navigation
            .pending
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            self.discard_remote_location(result);
            self.start_remote_location();
            return false;
        }
        let mut request = self.remote_navigation.pending.take().unwrap();
        if self.status_message == request.status {
            self.status_message = request.previous_status.clone();
        }
        let valid = request.generation == self.workspace_generation
            && request.origin.matches(self)
            && (request.source != Source::PathDialog
                || (self.file_browser_active() && crate::ui_modal::active(self).is_none()))
            && request.root == self.explorer.root
            && match (&self.remote_workspace, &request.workspace) {
                (Some(workspace), Some(original)) => {
                    workspace.view_root == original.view_root
                        && workspace.client.same_connection(&original.client)
                }
                (None, None) => true,
                _ => false,
            };
        if !valid {
            self.discard_remote_location(result);
            return true;
        }
        let result = match result {
            Ok(Location::Directory(_))
                if matches!(
                    request.source,
                    Source::CommitDetails | Source::EditorLink { file_only: true }
                ) =>
            {
                Err(std::io::Error::new(
                    std::io::ErrorKind::IsADirectory,
                    "Expected a file",
                ))
            }
            result => result,
        };
        let result = match result {
            Ok(Location::File(loaded)) => Ok(Some(loaded)),
            // The tab checks the size again, then asks before it loads.
            Err(error) if crate::large_file_open::unconfirmed_size(&error).is_some() => Ok(None),
            Ok(Location::Directory(path)) => Err(Ok(path)),
            Err(error) => Err(Err(error)),
        };
        match result {
            Err(Ok(path)) => {
                if let Source::Vim(action) = request.source {
                    match action {
                        VimLocation::Open(split) => crate::vim::directory::open(self, path, split),
                        VimLocation::ChangeDirectory => {
                            crate::vim::app_host::set_vim_cwd(self, path)
                        }
                    }
                } else if request.source == Source::PathDialog {
                    self.navigate_folder_browser(path);
                } else if request.source == Source::FileCommand {
                    self.remote_location_error(
                        request.source,
                        format!("{} is a folder, not a file", self.display_path_label(&path)),
                    );
                } else if request.source == Source::Terminal {
                    self.reveal_terminal_directory(&path);
                } else {
                    self.reveal_remote_directory(&path);
                }
            }
            Ok(loaded) => {
                if let Source::Vim(VimLocation::Open(split)) = request.source {
                    self.push_nav_history();
                    self.open_file_from_current_group(&request.path, split, loaded);
                    return true;
                }
                if request.source == Source::PathDialog {
                    self.folder_browser_action(crate::folder_browser::Action::Close);
                }
                self.push_nav_history();
                match loaded {
                    Some(loaded) => self.open_file_with_preloaded(&request.path, loaded),
                    None => self.open_file(&request.path),
                }
                self.finish_location_open(
                    &request.path,
                    request.line,
                    request.column,
                    request.source,
                );
            }
            Err(Err(error)) => {
                use std::io::ErrorKind::{IsADirectory, NotADirectory, NotFound};
                if error.kind() == NotFound
                    && let Source::Vim(VimLocation::Open(split)) = request.source
                {
                    crate::vim::app_host::new_ex_buffer(self, Some(request.path), split);
                    return true;
                }
                if matches!(error.kind(), NotFound | NotADirectory | IsADirectory)
                    && let Some(path) = request.fallback.pop_front()
                {
                    self.open_location_at(
                        path,
                        request.line,
                        request.column,
                        request.source,
                        request.fallback,
                    );
                    return true;
                }
                if request.source == Source::Terminal {
                    crate::app_terminal_links::show_path_error(
                        self,
                        &request.path,
                        error.to_string(),
                    );
                } else if matches!(
                    request.source,
                    Source::CommitDetails | Source::EditorLink { .. }
                ) {
                    self.remote_location_error(
                        request.source,
                        format!(
                            "Cannot open {}: {error}",
                            self.display_path_label(&request.path)
                        ),
                    );
                } else {
                    self.remote_location_error(request.source, error.to_string());
                }
            }
        }
        self.hide_chat_after_remote_location(request.source);
        true
    }

    pub(crate) fn apply_remote_location_progress(
        &mut self,
        id: u64,
        completed: u64,
        total: u64,
    ) -> bool {
        let Some(request) = self
            .remote_navigation
            .pending
            .as_ref()
            .filter(|request| request.id == id)
        else {
            return false;
        };
        if request.generation != self.workspace_generation || !request.origin.matches(self) {
            return false;
        }
        let percent = if total == 0 {
            100
        } else {
            ((completed as u128 * 100) / total as u128).min(100)
        };
        let status = format!(
            "Opening {} · {:.1}/{:.1} MiB ({percent}%)",
            self.display_path_label(&request.path),
            completed as f64 / 1_048_576.0,
            total as f64 / 1_048_576.0
        );
        let request = self.remote_navigation.pending.as_mut().unwrap();
        if self.status_message != request.status {
            return false;
        }
        if status == request.status {
            return false;
        }
        request.status = status.clone();
        self.status_message = status;
        true
    }

    fn discard_remote_location(&mut self, result: std::io::Result<Location>) {
        if let Ok(Location::File(loaded)) = result {
            self.background
                .spawn("remote-location-drop", move || drop(loaded));
        }
    }

    fn finish_location_open(
        &mut self,
        path: &Path,
        line: Option<u32>,
        column: u32,
        source: Source,
    ) {
        let center = matches!(source, Source::Terminal | Source::EditorLink { .. });
        if center {
            self.terminal_panel_focused = false;
        }
        if source == Source::CommitDetails && self.explorer_contains_file_path(path) {
            self.show_explorer_view();
            let filtered_out =
                self.explorer.find.filtering() && self.explorer.find_path(path).is_none();
            if filtered_out {
                self.explorer.find.filter = false;
                self.explorer.prepare_find();
                self.explorer.find.select_first = false;
            }
            if self.explorer.reveal_file_centered_deferred(path) || filtered_out {
                self.refresh_explorer_tree_async();
            }
        }
        if let Some(line) = line
            && let Some(editor) = self.editor_mut()
        {
            if !center {
                editor.set_cursor(line as usize, column as usize);
            } else if editor
                .file_path
                .as_deref()
                .is_some_and(|other| Self::same_open_path(other, path))
            {
                editor.set_centered_cursor(line as usize, column as usize);
            }
        }
    }

    fn reveal_remote_directory(&mut self, path: &Path) {
        self.show_explorer = true;
        self.sidebar_view = SidebarView::Explorer;
        self.active_pane = ActivePane::Explorer;
        if path == self.explorer.root {
            self.explorer.selected = 0;
            self.explorer.scroll_offset = 0;
        } else if self.explorer.reveal_file_deferred(path) {
            self.refresh_explorer_tree_async();
        }
    }
    fn remote_location_error(&mut self, source: Source, error: String) {
        match source {
            Source::Chat => self.chat.error = Some(error),
            Source::CommitDetails => {
                self.status_message = error.clone();
                self.notify_warn(error);
            }
            Source::Markdown | Source::FileCommand | Source::EditorLink { .. } => {
                self.notify_warn(error)
            }
            Source::PathDialog => self.folder_browser.error = Some(error),
            Source::Terminal => crate::app_terminal_links::show_error(self, error),
            Source::Vim(_) => self.vim.set_error(error),
        }
    }
    fn hide_chat_after_remote_location(&mut self, source: Source) {
        if source == Source::Chat && self.workbench_body_area.is_some_and(|area| area.width == 0) {
            self.chat.visible = false;
        }
    }
}

#[cfg(test)]
#[path = "app_remote_navigation_tests.rs"]
mod tests;
