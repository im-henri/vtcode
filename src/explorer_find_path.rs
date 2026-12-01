use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::{app::App, text_input::TextInputId};

impl App {
    pub(crate) fn sync_explorer_find_path(&mut self) {
        let path = self
            .explorer
            .find
            .directory
            .as_deref()
            .map_or_else(String::new, |directory| {
                if self.remote_workspace.is_some() {
                    self.display_path(directory)
                } else {
                    directory
                        .strip_prefix(&self.explorer.root)
                        .unwrap_or(directory)
                        .to_string_lossy()
                        .into_owned()
                }
            });
        let find = &mut self.explorer.find;
        find.path_cursor = path.len();
        find.path = path;
        find.path_anchor = None;
        find.pending_scope = None;
        find.path_error = None;
    }

    fn resolve_explorer_find_path(&self) -> Result<Option<PathBuf>, String> {
        let text = self.explorer.find.path.trim().trim_matches('"');
        if text.is_empty() {
            return Ok(None);
        }
        let directory = if let Some(remote) = &self.remote_workspace {
            let text = if remote.windows_paths() && !text.starts_with("file://") {
                let path = text.replace('\\', "/");
                if path.starts_with("//") {
                    format!("file:{path}")
                } else if path.as_bytes().get(1) == Some(&b':') {
                    format!("/{path}")
                } else {
                    path
                }
            } else {
                text.to_owned()
            };
            let directory = remote
                .resolve_from_key(&self.explorer.root, &text)
                .map_err(|error| error.to_string())?;
            // Host-absolute remote paths share the view-key namespace, but
            // are outside this Explorer's workspace tree.
            if remote
                .remote_path(&directory)
                .map_err(|error| error.to_string())?
                .is_absolute()
            {
                return Err("Choose a folder inside the workspace".to_owned());
            }
            directory
        } else {
            let path = if text.starts_with("file://") {
                url::Url::parse(text)
                    .ok()
                    .and_then(|url| url.to_file_path().ok())
                    .ok_or_else(|| "Invalid folder file URL".to_owned())?
            } else {
                self.explorer.root.join(text)
            };
            let root = crate::folder_browser::normalized_path(&self.explorer.root);
            let path = crate::folder_browser::normalized_path(&path);
            let relative = crate::native_paths::strip_prefix(&path, &root)
                .ok_or_else(|| "Choose a folder inside the workspace".to_owned())?;
            self.explorer.root.join(relative)
        };
        let relative = crate::native_paths::strip_prefix(&directory, &self.explorer.root)
            .ok_or_else(|| "Choose a folder inside the workspace".to_owned())?;
        Ok((!relative.as_os_str().is_empty()).then_some(directory))
    }

    fn validated_explorer_find_path(&mut self) -> Option<Option<PathBuf>> {
        match self.resolve_explorer_find_path() {
            Ok(directory) => {
                self.explorer.find.path_error = None;
                Some(directory)
            }
            Err(error) => {
                self.explorer.find.path_error = Some(error);
                None
            }
        }
    }

    pub(crate) fn schedule_explorer_find_path(&mut self) {
        let directory = self.validated_explorer_find_path();
        let find = &mut self.explorer.find;
        find.pending_scope = directory
            .filter(|directory| *directory != find.directory || find.stopped)
            .map(|directory| (Instant::now(), directory));
        if find.query.is_empty() {
            if let Some((_, directory)) = find.pending_scope.take() {
                find.directory = directory;
            }
        } else if self.search_debounce_ms == 0 && find.pending_scope.is_some() {
            self.update_explorer_find();
        }
    }

    pub(crate) fn explorer_find_path_wait(&self, now: Instant) -> Option<Duration> {
        let (start, _) = self.explorer.find.pending_scope.as_ref()?;
        self.workspace_visible.then(|| {
            Duration::from_millis(self.search_debounce_ms)
                .saturating_sub(now.saturating_duration_since(*start))
        })
    }

    pub(crate) fn poll_pending_explorer_find_path(&mut self, now: Instant) -> bool {
        if self.explorer_find_path_wait(now) != Some(Duration::ZERO) {
            return false;
        }
        self.update_explorer_find();
        true
    }

    pub(crate) fn apply_explorer_find_path(&mut self) {
        self.explorer.find.pending_scope = None;
        let Some(directory) = self.validated_explorer_find_path() else {
            return;
        };
        let changed = self.explorer.find.directory != directory;
        self.explorer.find.directory = directory;
        self.sync_explorer_find_path();
        if !self.explorer.find.query.is_empty() && (changed || self.explorer.find.stopped) {
            self.update_explorer_find();
        }
        self.focus_text_input(TextInputId::ExplorerFind);
    }

    pub(crate) fn restart_explorer_find(&mut self) {
        if self.explorer.find.query.is_empty() {
            return;
        }
        let Some(directory) = self.validated_explorer_find_path() else {
            return;
        };
        self.explorer.find.pending_scope = None;
        if self.explorer.find.directory != directory {
            self.explorer.find.directory = directory;
            self.update_explorer_find();
        } else {
            self.explorer.find.stopped = false;
            self.refresh_explorer_async();
        }
    }
}
