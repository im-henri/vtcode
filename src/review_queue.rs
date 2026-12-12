use crate::app::{ActivePane, App, GitFileChange, TabKind};
use crate::app_review_mode::ReviewView;
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::{Path, PathBuf};

type VersionKey = (String, bool);

#[derive(Default)]
pub(crate) struct Progress(FxHashMap<PathBuf, [FxHashMap<String, GitFileChange>; 2]>);

pub(crate) struct Entry {
    pub(crate) path: String,
    pub(crate) versions: [Option<usize>; 2],
    pub(crate) reviewed: [bool; 2],
    pub(crate) directory: bool,
}

impl Entry {
    pub(crate) fn done(&self) -> bool {
        !self.directory && self.first_pending().is_none()
    }

    fn first_pending(&self) -> Option<bool> {
        [false, true].into_iter().find(|&staged| {
            let i = usize::from(staged);
            self.versions[i].is_some() && !self.reviewed[i] && !self.directory
        })
    }

    fn preferred_version(&self) -> bool {
        self.first_pending().unwrap_or(self.versions[0].is_none())
    }
}

#[derive(Default)]
pub(crate) struct Queue {
    pub(crate) files: Vec<Entry>,
    pub(crate) selection: Option<(usize, bool)>,
    pub(crate) scroll: usize,
    pub(crate) pending: usize,
    pub(crate) reviewed: usize,
    // A file can have one marked comparison while the other is still pending.
    pub(crate) marked_versions: usize,
    pub(crate) dirty: bool,
    pub(crate) reveal: bool,
    repository: Option<PathBuf>,
    selected_version: Option<VersionKey>,
    available: bool,
}

impl Queue {
    pub(crate) fn selected(&self) -> Option<(&Entry, bool)> {
        let (index, staged) = self.selection?;
        Some((self.files.get(index)?, staged))
    }

    fn first_pending(&self) -> Option<(usize, bool)> {
        self.files
            .iter()
            .enumerate()
            .find_map(|(i, file)| file.first_pending().map(|staged| (i, staged)))
    }

    fn set_reviewed(&mut self, index: usize, staged: bool, reviewed: bool) {
        let entry = &mut self.files[index];
        if entry.reviewed[usize::from(staged)] == reviewed {
            return;
        }
        let was_done = entry.done();
        entry.reviewed[usize::from(staged)] = reviewed;
        if reviewed {
            self.marked_versions += 1;
        } else {
            self.marked_versions -= 1;
        }
        match (was_done, entry.done()) {
            (false, true) => {
                self.reviewed += 1;
                self.pending -= 1;
            }
            (true, false) => {
                self.reviewed -= 1;
                self.pending += 1;
            }
            _ => {}
        }
    }
}

impl App {
    pub(crate) fn in_change_review(&self) -> bool {
        self.review_view() == Some(ReviewView::Changes)
    }

    pub(crate) fn invalidate_review_queue(&mut self) {
        if let Some(mode) = &mut self.review_mode {
            mode.queue.dirty = true;
        }
    }

    pub(crate) fn invalidate_reviewed_paths(&mut self, paths: &FxHashSet<PathBuf>, metadata: bool) {
        if self.review_progress.0.is_empty() || (paths.is_empty() && !metadata) {
            return;
        }
        let changed = if metadata {
            // Index or ref updates can change a comparison without a worktree write.
            self.review_progress.0.clear();
            true
        } else {
            let canonical = self.repositories.canonical_workspace.as_deref();
            let relative = |path: &Path| {
                crate::native_paths::strip_prefix(path, &self.explorer.root)
                    .or_else(|| {
                        canonical.and_then(|root| crate::native_paths::strip_prefix(path, root))
                    })
                    .unwrap_or(path)
                    .to_owned()
            };
            let mut scopes = crate::app_git::refresh::WorktreePaths::new(
                paths.iter().map(|path| relative(path)).collect(),
            );
            scopes.set_ignore_case(cfg!(windows));
            let mut changed = false;
            self.review_progress.0.retain(|root, marks| {
                let before = marks[0].len();
                marks[0].retain(|file, _| {
                    !scopes.contains(&relative(&root.join(file)).to_string_lossy())
                });
                changed |= before != marks[0].len();
                marks.iter().any(|versions| !versions.is_empty())
            });
            changed
        };
        if changed {
            self.invalidate_review_queue();
        }
    }

    /// Reconcile status and folder expansion without changing the order of
    /// the file being inspected.
    pub(crate) fn sync_review_queue(&mut self) {
        if !self.in_change_review() {
            return;
        }
        let root = self.source_control_root().to_owned();
        let mode = self.review_mode.as_ref().unwrap();
        let available = self.source_control_repository_state
            == crate::app::SourceControlRepositoryState::Available
            && (!self.repositories.discovered || self.repositories.expanded);
        if !mode.queue.dirty
            && mode.queue.repository.as_ref() == Some(&root)
            && mode.queue.available == available
        {
            if let Some((index, staged)) = mode.queue.selection
                && !self
                    .active_diff_tab_id()
                    .is_some_and(|id| self.is_review_diff_preview(TabKind::Diff(id)))
                && self
                    .selected_review_change()
                    .is_some_and(|change| !change.directory && !change.is_unmerged())
            {
                self.inspect_review_version(index, staged);
            }
            return;
        }
        let old = (mode.queue.repository.as_ref() == Some(&root))
            .then(|| mode.queue.selected_version.clone())
            .flatten();
        let scroll = mode.queue.scroll;
        let mut files = Vec::<Entry>::new();
        let mut paths = FxHashMap::default();
        let marks = self.review_progress.0.get(&root);
        let mut marked_versions = 0;
        if available {
            for (index, change) in self.source_control_view_files().iter().enumerate() {
                if !self.source_control_file_visible(index) {
                    continue;
                }
                let entry_index = *paths.entry(change.path.as_str()).or_insert_with(|| {
                    let index = files.len();
                    files.push(Entry {
                        path: change.path.clone(),
                        versions: [None; 2],
                        reviewed: [false; 2],
                        directory: change.directory,
                    });
                    index
                });
                let entry = &mut files[entry_index];
                let version = usize::from(change.staged);
                entry.versions[version] = Some(index);
                entry.reviewed[version] = marks
                    .and_then(|marks| marks[version].get(change.path.as_str()))
                    == Some(change);
                marked_versions += usize::from(entry.reviewed[version]);
            }
        }
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let reviewed = files.iter().filter(|file| file.done()).count();
        let pending = files
            .iter()
            .filter(|file| file.first_pending().is_some())
            .count();
        let previous = old.and_then(|(path, staged)| {
            let index = files.binary_search_by(|file| file.path.cmp(&path)).ok()?;
            let entry = &files[index];
            let version = if entry.versions[usize::from(staged)].is_some() {
                staged
            } else {
                entry.preferred_version()
            };
            Some((index, version))
        });
        let mode = self.review_mode.as_mut().unwrap();
        mode.queue.files = files;
        mode.queue.scroll = scroll;
        mode.queue.pending = pending;
        mode.queue.reviewed = reviewed;
        mode.queue.marked_versions = marked_versions;
        mode.queue.dirty = false;
        mode.queue.repository = Some(root);
        mode.queue.available = available;
        let chosen = previous.or_else(|| mode.queue.first_pending());
        self.show_review_selection(chosen);
    }

    fn show_review_selection(&mut self, selection: Option<(usize, bool)>) {
        if let Some((index, staged)) = selection {
            self.inspect_review_version(index, staged);
        } else {
            let mode = self.review_mode.as_mut().unwrap();
            mode.queue.selection = None;
            mode.queue.selected_version = None;
            self.close_review_diff();
        }
    }

    pub(crate) fn select_review_file(&mut self, index: usize) {
        let Some(entry) = self
            .review_mode
            .as_ref()
            .and_then(|mode| mode.queue.files.get(index))
        else {
            return;
        };
        let staged = entry.preferred_version();
        if entry.directory {
            let source = entry.versions[usize::from(staged)].unwrap();
            let expand = !self.source_control_folder_expanded(&entry.path);
            self.inspect_review_version(index, staged);
            self.set_source_control_folder_expanded(source, expand);
            return;
        }
        self.inspect_review_version(index, staged);
    }

    pub(crate) fn inspect_review_version(&mut self, index: usize, staged: bool) {
        let source = self
            .review_mode
            .as_ref()
            .and_then(|mode| mode.queue.files.get(index)?.versions[usize::from(staged)]);
        let Some(change) = source
            .and_then(|i| self.source_control_view_files().get(i))
            .cloned()
        else {
            return;
        };
        let mode = self.review_mode.as_mut().unwrap();
        let changed_selection = mode
            .queue
            .selected_version
            .as_ref()
            .is_none_or(|(path, version)| path != &change.path || *version != staged);
        mode.queue.reveal |= mode.queue.selection != Some((index, staged));
        mode.queue.selection = Some((index, staged));
        mode.queue.selected_version = Some((change.path.clone(), staged));
        if changed_selection {
            mode.patch = Default::default();
        }
        if change.directory || change.is_unmerged() {
            self.close_review_diff();
            return;
        }
        let repository = self.source_control_root().to_owned();
        let path = self.workspace_file_path(&repository.join(&change.path));
        let pane = self.active_pane;
        let already_open = self.active_diff_tab_id().is_some_and(|id| {
            self.is_review_diff_preview(TabKind::Diff(id))
                && self.tabs.get(self.active_tab).is_some_and(|tab| {
                    !tab.editor.load_failed
                        && self.diff_tabs.staged_for_tab(tab) == Some(staged)
                        && self.diff_tabs.repository_for_tab(tab) == Some(repository.as_path())
                        && tab
                            .editor
                            .file_path
                            .as_deref()
                            .is_some_and(|open| Self::same_open_path(open, &path))
                })
        });
        if !already_open {
            self.open_review_diff(&path, change.status == 'D', staged, &repository);
            self.active_pane = pane;
        }
    }

    pub(crate) fn selected_review_change(&self) -> Option<&GitFileChange> {
        let (entry, staged) = self.review_mode.as_ref()?.queue.selected()?;
        self.source_control_view_files()
            .get(entry.versions[usize::from(staged)]?)
    }

    pub(crate) fn inspect_review_change(&mut self, source: usize) {
        self.sync_review_queue();
        let Some(mode) = &self.review_mode else {
            return;
        };
        if let Some((index, version)) = mode.queue.files.iter().enumerate().find_map(|(i, file)| {
            file.versions
                .iter()
                .position(|&entry| entry == Some(source))
                .map(|version| (i, version))
        }) {
            if mode.queue.files[index].directory {
                self.select_review_file(index);
            } else {
                self.inspect_review_version(index, version == 1);
            }
        }
    }

    pub(crate) fn step_review_file(&mut self, delta: isize) {
        self.sync_review_queue();
        let Some(mode) = self.review_mode.as_ref() else {
            return;
        };
        let count = mode.queue.files.len();
        if count == 0 {
            return;
        }
        let next = mode.queue.selection.map_or(0, |(index, _)| {
            index.saturating_add_signed(delta).min(count - 1)
        });
        let staged = mode.queue.files[next].preferred_version();
        self.inspect_review_version(next, staged);
    }

    pub(crate) fn selected_review_is_marked(&self) -> bool {
        self.review_mode
            .as_ref()
            .and_then(|mode| mode.queue.selected())
            .is_some_and(|(entry, staged)| entry.reviewed[usize::from(staged)])
    }

    pub(crate) fn can_mark_reviewed(&self) -> bool {
        let Some(change) = self.selected_review_change() else {
            return false;
        };
        self.review_mode
            .as_ref()
            .is_some_and(|mode| !mode.queue.dirty)
            && !self.selected_review_is_marked()
            && (change.is_unmerged()
                || self.active_diff_tab_id().is_some_and(|id| {
                    self.is_review_diff_preview(TabKind::Diff(id))
                        && self.diff_tabs.source_control_diff_is_current(id)
                }))
    }

    pub(crate) fn mark_reviewed_and_next(&mut self) {
        if !self.can_mark_reviewed() {
            return;
        }
        let change = self.selected_review_change().unwrap().clone();
        let mode = self.review_mode.as_mut().unwrap();
        let (index, staged) = mode.queue.selection.unwrap();
        let root = mode.queue.repository.as_ref().unwrap().clone();
        mode.queue.set_reviewed(index, staged, true);
        self.review_progress.0.entry(root).or_default()[usize::from(staged)]
            .insert(change.path.clone(), change);
        let next = mode.queue.files[index]
            .first_pending()
            .map(|staged| (index, staged))
            .or_else(|| {
                let files = &mode.queue.files;
                ((index + 1)..files.len())
                    .chain(0..index)
                    .find_map(|next| files[next].first_pending().map(|staged| (next, staged)))
            });
        self.show_review_selection(next);
    }

    pub(crate) fn set_all_reviewed(&mut self, reviewed: bool) {
        let root = self.source_control_root().to_owned();
        let Some(queue) = self.review_mode.as_mut().map(|mode| &mut mode.queue) else {
            return;
        };
        // Only update comparisons from the queue the user actually clicked.
        if queue.dirty || queue.repository.as_ref() != Some(&root) {
            return;
        }
        let changes = self.untracked_folders.rows(&self.source_control_files);
        let marks = self.review_progress.0.entry(root.clone()).or_default();
        for index in 0..queue.files.len() {
            let file = &queue.files[index];
            if file.directory {
                continue;
            }
            for source in file.versions.into_iter().flatten() {
                let change = &changes[source];
                let version = usize::from(change.staged);
                if reviewed {
                    marks[version].insert(change.path.clone(), change.clone());
                } else {
                    marks[version].remove(&change.path);
                }
                queue.set_reviewed(index, change.staged, reviewed);
            }
        }
        if marks.iter().all(|versions| versions.is_empty()) {
            self.review_progress.0.remove(&root);
        }
        let selection = queue.first_pending();
        self.show_review_selection(selection);
    }

    pub(crate) fn unmark_reviewed(&mut self) {
        let Some(queue) = self.review_mode.as_mut().map(|mode| &mut mode.queue) else {
            return;
        };
        let Some((index, staged)) = queue.selection else {
            return;
        };
        let entry = &queue.files[index];
        let version = usize::from(staged);
        if queue.dirty || !entry.reviewed[version] {
            return;
        }
        if let Some(repository) = &queue.repository
            && let Some(marks) = self.review_progress.0.get_mut(repository)
        {
            marks[version].remove(&entry.path);
            if marks.iter().all(|versions| versions.is_empty()) {
                self.review_progress.0.remove(repository);
            }
        }
        queue.set_reviewed(index, staged, false);
    }

    pub(crate) fn edit_review_file(&mut self) {
        let Some(change) = self
            .selected_review_change()
            .filter(|change| change.status != 'D' && !change.directory)
        else {
            return;
        };
        let path = self.workspace_file_path(&self.source_control_root().join(&change.path));
        self.exit_review_mode();
        self.active_pane = ActivePane::Editor;
        self.open_file(&path);
    }
}
