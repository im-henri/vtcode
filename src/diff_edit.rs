//! Editing the right side of Source Control diffs, as VS Code allows.
//!
//! Unstaged: an unstaged diff never owns unsaved text. Its editor is another
//! view of the file's shared document, like a split of a file tab, and the
//! first edit made while no file tab is open opens one in the background.
//! Saving, closing, session recovery, language servers and external reloads
//! then keep their ordinary file-tab rules, and the comparison follows the
//! buffer.
//!
//! Staged: the right side is the staged text itself. Its edits are unsaved
//! changes of the tab (`Tab::index_edit`), and saving writes them into the Git
//! index without touching the working tree, locally or over SSH.
use super::*;

/// A tab position: `None` is the focused group, whose tabs live in `App::tabs`.
type Location = (Option<usize>, usize);

impl App {
    fn tab_at(&self, (group, index): Location) -> &Tab {
        match group {
            None => &self.tabs[index],
            Some(group) => &self.groups[group].tabs[index],
        }
    }

    fn tab_at_mut(&mut self, (group, index): Location) -> &mut Tab {
        match group {
            None => &mut self.tabs[index],
            Some(group) => &mut self.groups[group].tabs[index],
        }
    }

    /// Link unstaged diff tabs with their file's document, open that file when
    /// an unlinked view was edited, and recompare views whose buffer changed.
    pub(crate) fn sync_editable_diff_tabs(&mut self) {
        // Review mode lays out its own read-only comparisons.
        if self.diff_tabs.source_control.is_empty() || self.in_review_mode() {
            return;
        }
        let mut locations: Vec<Location> = (0..self.tabs.len()).map(|i| (None, i)).collect();
        for (group, state) in self.groups.iter().enumerate() {
            if group != self.active_group {
                locations.extend((0..state.tabs.len()).map(|i| (Some(group), i)));
            }
        }
        let mut diffs = Vec::new();
        let mut staged = Vec::new();
        for &at in &locations {
            let tab = self.tab_at(at);
            let TabKind::Diff(id) = tab.kind else {
                continue;
            };
            let Some(origin) = self.diff_tabs.source_control.get(&id) else {
                continue;
            };
            if origin.loading_preview {
                continue;
            }
            if origin.staged {
                // Every view of a staged diff guards its unsaved index text.
                staged.push((at, id));
            } else if !diffs.iter().any(|&(_, other)| other == id) {
                diffs.push((at, id));
            }
        }
        let mut dirty = false;
        let mut seen = Vec::new();
        for (at, id) in staged {
            self.tab_at_mut(at).index_edit = true;
            if !seen.contains(&id) {
                seen.push(id);
                dirty |= self.sync_index_diff_tab(at, id);
            }
        }
        for (at, id) in diffs {
            let (changed, inserted) = self.sync_editable_diff_tab(at, id, &locations);
            dirty |= changed;
            if inserted {
                // Positions moved; the next pass handles the remaining views.
                break;
            }
        }
        if dirty {
            self.refresh_dirty_source_control_diffs();
        }
    }

    /// Returns (needs a refresh, opened a file tab).
    fn sync_editable_diff_tab(
        &mut self,
        at: Location,
        id: u64,
        locations: &[Location],
    ) -> (bool, bool) {
        let Some(path) = self.tab_at(at).editor.file_path.clone() else {
            return (false, false);
        };
        let peers: Vec<Location> = locations
            .iter()
            .copied()
            .filter(|&peer| {
                let tab = self.tab_at(peer);
                tab.kind == TabKind::File
                    && tab
                        .editor
                        .file_path
                        .as_deref()
                        .is_some_and(|other| Self::same_open_path(other, &path))
            })
            .collect();
        let diff = &self.tab_at(at).editor;
        let linked = peers
            .iter()
            .any(|&peer| self.tab_at(peer).editor.same_document(diff));
        if linked {
            self.diff_tabs.linked.insert(id);
            let editor = &mut self.tab_at_mut(at).editor;
            editor.refresh_document();
            let (version, rope, plain) = (
                editor.content_version,
                editor.rope.clone(),
                !editor.large_file_mode && editor.encoding != "Binary",
            );
            if plain && self.diff_tabs.owner == Some(id) {
                // Edits typed here reach language servers like a file tab's.
                self.queue_lsp_document_sync(path, version, rope);
            }
            return (self.diff_view_is_stale(id, version), false);
        }
        if self.diff_tabs.linked.remove(&id) {
            self.unlink_diff_editor(at, id);
            return (true, false);
        }
        let diff = &self.tab_at(at).editor;
        if diff.bg_loading {
            return (false, false);
        }
        let peer = peers.iter().copied().find(|&peer| {
            let editor = &self.tab_at(peer).editor;
            !editor.bg_loading && !editor.load_failed
        });
        if let Some(peer) = peer {
            // Two different edits of one file are never merged silently.
            if diff.modified {
                return (false, false);
            }
            let mut editor = std::mem::replace(
                &mut self.tab_at_mut(at).editor,
                crate::editor::Editor::new(),
            );
            editor.copy_document_from(&self.tab_at(peer).editor);
            self.tab_at_mut(at).editor = editor;
            self.diff_tabs.linked.insert(id);
            self.invalidate_diff_view_version(id);
            return (true, false);
        }
        if diff.modified && peers.is_empty() {
            self.open_file_tab_for_diff_edit(at, id);
            return (
                self.diff_view_is_stale(id, self.tab_at(at).editor.content_version),
                true,
            );
        }
        // A file tab still loading becomes the document to share.
        let editable = peers.is_empty()
            && !self.default_read_only
            && !diff.load_failed
            && !diff.disk_unavailable
            && !diff.large_file_mode
            && diff.encoding != "Binary"
            && diff.save_content_error().is_none();
        self.tab_at_mut(at).editor.read_only = !editable;
        (false, false)
    }

    /// Whether the shown comparison was made from another buffer version.
    fn diff_view_is_stale(&mut self, id: u64, version: u64) -> bool {
        let shown = if self.diff_tabs.owner == Some(id) {
            if self.pending_git_compare_path.is_some() {
                return false;
            }
            self.compare_diff_target_version
        } else {
            match self.diff_tabs.views.get(&id) {
                Some(view) if !view.pending => view.target_version,
                _ => return false,
            }
        };
        let stale = shown.is_some_and(|shown| shown != version);
        if stale {
            self.diff_tabs.dirty.insert(id);
        }
        stale
    }

    /// Force the next refresh to compare again even if versions coincide.
    fn invalidate_diff_view_version(&mut self, id: u64) {
        if self.diff_tabs.owner == Some(id) {
            self.compare_diff_target_version = None;
        } else if let Some(view) = self.diff_tabs.views.get_mut(&id) {
            view.target_version = None;
        }
        self.diff_tabs.dirty.insert(id);
    }

    /// The file tab closed. Saved text stays; edits discarded with the file
    /// tab leave this view too, which reads the working tree again.
    fn unlink_diff_editor(&mut self, at: Location, id: u64) {
        let limit = self.large_file_threshold_mb.saturating_mul(1024 * 1024);
        let editor = &mut self.tab_at_mut(at).editor;
        editor.refresh_document();
        if editor.modified {
            let saved = editor.saved_rope.clone().unwrap_or_default();
            let encoding = editor.saved_encoding;
            let position = (
                editor.cursor_line,
                editor.cursor_col,
                editor.scroll_offset,
                editor.horizontal_scroll,
            );
            let size = saved.len_bytes() as u64;
            editor.detach_document();
            editor.apply_bg_loaded(saved, encoding, size, limit);
            editor.cursor_line = position.0.min(editor.line_count().saturating_sub(1));
            editor.cursor_col = position.1.min(editor.line_len(editor.cursor_line));
            editor.scroll_offset = position.2.min(editor.line_count().saturating_sub(1));
            editor.horizontal_scroll = position.3;
        }
        if let Some(origin) = self.diff_tabs.source_control.get_mut(&id) {
            origin.epoch = origin.epoch.wrapping_add(1);
            origin.dirty.worktree = true;
        }
        self.invalidate_diff_view_version(id);
    }

    /// Give the edited text of an unlinked view a file tab, inserted after it
    /// without focus, so unsaved changes are protected like any other.
    fn open_file_tab_for_diff_edit(&mut self, at: Location, id: u64) {
        let mut editor = self.duplicate_editor(&self.tab_at(at).editor);
        editor.word_wrap =
            editor.preferred_word_wrap(self.default_word_wrap, &self.word_wrap_by_file_type);
        let name = editor.file_name().to_string();
        let sync = (!editor.large_file_mode && editor.encoding != "Binary")
            .then(|| editor.file_path.clone())
            .flatten()
            .map(|path| (path, editor.content_version, editor.rope.clone()));
        let tab = Tab::new_file(editor);
        match at {
            (None, index) => {
                let inserted = self.insert_tab_at(index + 1, tab);
                if inserted <= self.active_tab {
                    self.active_tab += 1;
                }
            }
            (Some(group), index) => {
                let group = &mut self.groups[group];
                let inserted = (index + 1).min(group.tabs.len());
                group.tabs.insert(inserted, tab);
                if inserted <= group.active_tab {
                    group.active_tab += 1;
                }
                for recent in &mut group.tab_mru_order {
                    if *recent >= inserted {
                        *recent += 1;
                    }
                }
            }
        }
        self.diff_tabs.linked.insert(id);
        if let Some((path, version, rope)) = sync {
            self.queue_lsp_document_sync(path, version, rope);
        }
        self.status_message = format!("Editing {name}; unsaved changes are kept in its tab");
    }

    /// The working-tree file a save from the focused diff tab writes, if any.
    pub(crate) fn editable_diff_save_path(&mut self) -> Option<PathBuf> {
        let TabKind::Diff(id) = self.tabs.get(self.active_tab)?.kind else {
            return None;
        };
        self.sync_editable_diff_tabs();
        self.diff_tabs
            .linked
            .contains(&id)
            .then(|| self.editor().and_then(|editor| editor.file_path.clone()))
            .flatten()
    }

    /// A staged diff edits the staged text itself, as VS Code's staged editor
    /// does: no file tab is involved, and saving writes the Git index.
    fn sync_index_diff_tab(&mut self, at: Location, id: u64) -> bool {
        let staged_blob = self
            .diff_tabs
            .source_control
            .get(&id)
            .and_then(|origin| origin.revisions)
            .is_some_and(|revisions| revisions.index.is_some());
        let editor = &self.tab_at(at).editor;
        let version = editor.content_version;
        // Edited text stays editable even if the file was unstaged meanwhile;
        // saving then reports why it cannot be written.
        if !editor.modified {
            let editable = staged_blob
                && !self.default_read_only
                && !editor.bg_loading
                && !editor.load_failed
                && !editor.large_file_mode
                && editor.encoding != "Binary";
            self.tab_at_mut(at).editor.read_only = !editable;
        }
        self.diff_view_is_stale(id, version)
    }

    fn index_write(&self, tab: &Tab) -> Option<IndexWrite> {
        let TabKind::Diff(diff) = tab.kind else {
            return None;
        };
        if !tab.index_edit {
            return None;
        }
        let path = tab.editor.file_path.clone()?;
        Some(IndexWrite {
            diff,
            repository: self
                .diff_tabs
                .repository_for_tab(tab)
                .map(Path::to_owned)
                .or_else(|| self.repository_hint_for_path(&path)),
            path,
            rope: tab.editor.rope.clone(),
            version: tab.editor.content_version,
        })
    }

    /// Ctrl+S in a staged diff. Returns false when the focused tab is not one.
    pub(crate) fn save_index_edit(&mut self) -> bool {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return false;
        };
        let Some(write) = self.index_write(tab) else {
            return false;
        };
        if !tab.editor.modified {
            return true;
        }
        if self.diff_tabs.index_writes.contains(&write.diff) {
            self.notify("The staged version is still being saved");
            return true;
        }
        self.diff_tabs.index_writes.insert(write.diff);
        self.status_message = "Saving the staged version...".into();
        let sender = self.background.sender.clone();
        let remote = self.remote_workspace.clone();
        self.background.spawn("git-write-index", move || {
            let result = write.run(remote.as_ref(), None);
            let _ = sender.send(crate::background::BackgroundResult::IndexWritten {
                diff: write.diff,
                version: write.version,
                rope: write.rope,
                path: write.path,
                result,
            });
        });
        true
    }

    /// Save unsaved staged edits before closing (`only`, a focused-group tab)
    /// or quitting (every tab). The dialogs wait for this result.
    pub(crate) fn save_index_edits_now(&mut self, only: Option<usize>) -> Result<(), String> {
        let mut locations: Vec<Location> = match only {
            Some(index) => vec![(None, index)],
            None => (0..self.tabs.len()).map(|i| (None, i)).collect(),
        };
        if only.is_none() {
            for (group, state) in self.groups.iter().enumerate() {
                if group != self.active_group {
                    locations.extend((0..state.tabs.len()).map(|i| (Some(group), i)));
                }
            }
        }
        let mut written: Vec<u64> = Vec::new();
        for at in locations {
            let tab = self.tab_at_mut(at);
            tab.editor.refresh_document();
            let tab = self.tab_at(at);
            if !tab.has_unsaved_changes() {
                continue;
            }
            let Some(write) = self.index_write(tab) else {
                continue;
            };
            if written.contains(&write.diff) {
                continue;
            }
            if self.diff_tabs.index_writes.contains(&write.diff) {
                return Err("Wait for the staged version to finish saving".into());
            }
            let name = tab.editor.file_name().to_string();
            write
                .run(
                    self.remote_workspace.as_ref(),
                    Some(std::time::Duration::from_secs(30)),
                )
                .map_err(|error| format!("Could not save the staged version of {name}: {error}"))?;
            written.push(write.diff);
            self.mark_index_saved(write.diff, write.version, &write.rope);
            self.after_index_write(write.path);
        }
        Ok(())
    }

    pub(crate) fn finish_index_write(
        &mut self,
        diff: u64,
        version: u64,
        rope: &ropey::Rope,
        path: PathBuf,
        result: Result<(), String>,
    ) {
        self.diff_tabs.index_writes.remove(&diff);
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into(),
        );
        match result {
            Ok(()) => {
                self.mark_index_saved(diff, version, rope);
                self.after_index_write(path);
                self.status_message = format!("Saved the staged version of {name}");
            }
            Err(error) => {
                let message = format!(
                    "Could not save the staged version of {name}: {error}. Your edits remain unsaved."
                );
                self.status_message.clone_from(&message);
                self.notify_error(message);
            }
        }
    }

    fn mark_index_saved(&mut self, diff: u64, version: u64, rope: &ropey::Rope) {
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
            .filter(|tab| tab.kind == TabKind::Diff(diff))
        {
            let editor = &mut tab.editor;
            editor.refresh_document();
            // Text typed while the write ran stays unsaved against what was written.
            let current =
                editor.content_version == version && crate::rope_changes::equal(&editor.rope, rope);
            let saved = if current {
                editor.rope.clone()
            } else {
                rope.clone()
            };
            let encoding = editor.encoding;
            editor.record_saved_snapshot_with_encoding(saved, encoding);
        }
    }

    /// The index changed: refresh status, gutters and both diffs of the file.
    fn after_index_write(&mut self, path: PathBuf) {
        if let Some(remote) = &self.remote_workspace {
            remote.invalidate_git_sources();
        }
        self.refresh_source_control_async();
        self.refresh_git_line_status_async();
        self.explorer.invalidate_git_decorations();
        self.refresh_explorer_tree_async();
        self.refresh_source_control_diff_git_changed(&std::iter::once(path).collect());
    }

    pub(crate) fn index_write_pending(&self, tab: &Tab) -> bool {
        matches!(tab.kind, TabKind::Diff(id) if self.diff_tabs.index_writes.contains(&id))
    }
}

/// A staged diff's buffer on its way to the Git index.
struct IndexWrite {
    diff: u64,
    path: PathBuf,
    repository: Option<PathBuf>,
    rope: ropey::Rope,
    version: u64,
}

impl IndexWrite {
    fn run(
        &self,
        remote: Option<&crate::remote::workspace::Workspace>,
        timeout: Option<std::time::Duration>,
    ) -> Result<(), String> {
        let text = self.rope.to_string();
        match remote {
            Some(remote) => {
                if !remote.client.connected() {
                    return Err("The remote connection is unavailable".into());
                }
                remote
                    .write_index(&self.path, self.repository.as_deref(), text, timeout)
                    .map_err(|error| error.to_string())
            }
            None => {
                crate::git_diff_sources::write_index(&self.path, self.repository.as_deref(), &text)
            }
        }
    }
}
