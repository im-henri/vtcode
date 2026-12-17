//! Editing the working-tree side of an unstaged Source Control diff.
//!
//! A diff tab never owns unsaved text. Its editor is another view of the
//! file's shared document, like a split of a file tab, and the first edit made
//! while no file tab is open opens one in the background. Saving, closing,
//! session recovery, language servers and external reloads then keep their
//! ordinary file-tab rules, and the comparison follows the buffer.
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
        for &at in &locations {
            let tab = self.tab_at(at);
            if let TabKind::Diff(id) = tab.kind
                && self
                    .diff_tabs
                    .source_control
                    .get(&id)
                    .is_some_and(|origin| !origin.staged && !origin.loading_preview)
                && !diffs.iter().any(|&(_, other)| other == id)
            {
                diffs.push((at, id));
            }
        }
        let mut dirty = false;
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
}
