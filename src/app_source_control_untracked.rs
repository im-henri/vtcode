use super::{App, ChangeKey, GitFileChange, key};
use crate::{
    app_git::{changes::list_untracked_folder, refresh::WorktreePaths},
    background::{BackgroundResult, CancellationToken},
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct UntrackedFolders {
    folders: FxHashMap<PathBuf, Folder>,
    // Keep details out of the status cache and repository-wide operations.
    rows: Option<Vec<GitFileChange>>,
}

#[derive(Default)]
struct Folder {
    files: Vec<GitFileChange>,
    request: Option<CancellationToken>,
    refresh_pending: bool,
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Some(request) = &self.request {
            request.cancel();
        }
    }
}

pub(crate) struct FolderFiles {
    directory: PathBuf,
    request: CancellationToken,
    files: Result<Vec<String>, String>,
}

impl UntrackedFolders {
    pub(crate) fn rows<'a>(&'a self, status: &'a [GitFileChange]) -> &'a [GitFileChange] {
        self.rows.as_deref().unwrap_or(status)
    }
}

impl App {
    pub(crate) fn source_control_view_files(&self) -> &[GitFileChange] {
        self.untracked_folders.rows(&self.source_control_files)
    }

    pub(super) fn focused_source_control_change(&self) -> Option<ChangeKey> {
        self.source_control_view_files()
            .get(self.source_control_selected)
            .map(key)
    }

    pub(crate) fn source_control_folder_expanded(&self, directory: &str) -> bool {
        self.untracked_folders
            .folders
            .contains_key(Path::new(directory))
    }

    pub(crate) fn source_control_folder_loading(&self, directory: &str) -> bool {
        self.untracked_folders
            .folders
            .get(Path::new(directory))
            .is_some_and(|folder| folder.files.is_empty() && folder.request.is_some())
    }

    pub(crate) fn source_control_expanded_parent(&self, path: &Path) -> Option<&Path> {
        if self.untracked_folders.rows.is_none() {
            return None;
        }
        path.ancestors().skip(1).find_map(|parent| {
            self.untracked_folders
                .folders
                .get_key_value(parent)
                .map(|(directory, _)| directory.as_path())
        })
    }

    pub(crate) fn set_source_control_folder_expanded(&mut self, index: usize, expand: bool) {
        let Some(file) = self.source_control_view_files().get(index).filter(|file| {
            self.source_control_enabled
                && self.sc_visibility.untracked
                && file.directory
                && file.status == '?'
                && !file.staged
        }) else {
            return;
        };
        if expand == self.source_control_folder_expanded(&file.path) {
            return;
        }
        let directory = PathBuf::from(&file.path);
        let focused = key(file);
        self.select_source_control_file(index, false, false);
        if expand {
            self.untracked_folders
                .folders
                .insert(directory.clone(), Folder::default());
            self.request_untracked_folder(directory);
        } else {
            self.untracked_folders.folders.remove(&directory);
            self.rebuild_source_control_rows(Some(focused));
        }
    }

    fn request_untracked_folder(&mut self, directory: PathBuf) {
        let folder = self.untracked_folders.folders.get_mut(&directory).unwrap();
        if folder.request.is_some() {
            folder.refresh_pending = true;
            return;
        }
        let request = CancellationToken::new();
        folder.request = Some(request.clone());
        let root = self.source_control_root().to_owned();
        let remote = self.remote_workspace.clone();
        let sender = self.repository_sender();
        self.background.spawn("git-untracked-folder", move || {
            if request.is_cancelled() || sender.is_cancelled() {
                return;
            }
            let files = if let Some(remote) = remote {
                remote
                    .git_untracked_files(&root, &directory, &request)
                    .map_err(|error| error.to_string())
            } else {
                list_untracked_folder(&root, &directory, &request).map(|paths| {
                    paths
                        .into_iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect()
                })
            };
            if !request.is_cancelled() {
                let _ = sender.send(BackgroundResult::UntrackedFolderFiles(FolderFiles {
                    directory,
                    request,
                    files,
                }));
            }
        });
    }

    pub(crate) fn finish_untracked_folder(&mut self, result: FolderFiles) -> bool {
        let FolderFiles {
            directory,
            request,
            files,
        } = result;
        let Some(folder) = self
            .untracked_folders
            .folders
            .get_mut(&directory)
            .filter(|folder| {
                folder
                    .request
                    .as_ref()
                    .is_some_and(|pending| pending.same_task(&request))
            })
        else {
            return false;
        };
        folder.request = None;
        if std::mem::take(&mut folder.refresh_pending) {
            self.request_untracked_folder(directory);
            return false;
        }
        match files {
            Ok(mut files) => {
                files.sort_unstable();
                files.dedup();
                folder.files = files
                    .into_iter()
                    .map(|path| GitFileChange {
                        path,
                        original_path: None,
                        staged: false,
                        status: '?',
                        directory: false,
                    })
                    .collect();
            }
            Err(error) => {
                self.untracked_folders.folders.remove(&directory);
                self.status_message = format!(
                    "Could not expand {} ({error})",
                    self.git_path_label(&directory.to_string_lossy())
                );
                self.notify_warn(self.status_message.clone());
            }
        }
        self.rebuild_source_control_rows(self.focused_source_control_change());
        true
    }

    pub(super) fn refresh_untracked_folders(
        &mut self,
        focused: Option<ChangeKey>,
        changed: Option<&WorktreePaths>,
    ) {
        if !self.untracked_folders.folders.is_empty() {
            let directories: FxHashSet<_> = self
                .source_control_files
                .iter()
                .filter(|file| file.directory && file.status == '?' && !file.staged)
                .map(|file| Path::new(&file.path))
                .collect();
            self.untracked_folders
                .folders
                .retain(|directory, _| directories.contains(directory.as_path()));
            let refresh: Vec<_> = self
                .untracked_folders
                .folders
                .keys()
                .filter(|directory| {
                    changed.is_none_or(|paths| {
                        paths.contains(&directory.to_string_lossy())
                            || paths.paths.iter().any(|path| path.starts_with(directory))
                    })
                })
                .cloned()
                .collect();
            for directory in refresh {
                self.request_untracked_folder(directory);
            }
        }
        self.rebuild_source_control_rows(focused);
    }

    pub(crate) fn clear_untracked_folder_views(&mut self) {
        if !self.untracked_folders.folders.is_empty() {
            let focused = self.focused_source_control_change();
            self.untracked_folders.folders.clear();
            self.rebuild_source_control_rows(focused);
        }
    }

    fn rebuild_source_control_rows(&mut self, focused: Option<ChangeKey>) {
        self.invalidate_review_queue();
        let folders = &self.untracked_folders.folders;
        self.untracked_folders.rows = folders
            .values()
            .any(|folder| !folder.files.is_empty())
            .then(|| {
                let mut rows = Vec::new();
                for file in &self.source_control_files {
                    rows.push(file.clone());
                    if file.directory
                        && let Some(folder) = folders.get(Path::new(&file.path))
                    {
                        rows.extend(folder.files.iter().cloned());
                    }
                }
                rows
            });
        self.source_control_selected = self.source_control_selection.reconcile_focused(
            focused,
            self.source_control_selected,
            self.untracked_folders.rows(&self.source_control_files),
            self.sc_visibility,
        );
    }
}
