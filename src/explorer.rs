use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[path = "explorer_width.rs"]
mod width;
pub(crate) use width::GitBadgeVisibility;

#[path = "explorer_selection.rs"]
mod selection;
pub(crate) use selection::Selection;

#[path = "explorer_disk_cache.rs"]
mod disk_cache;
use disk_cache::DirectoryCache;

#[path = "explorer_git.rs"]
mod git;
#[path = "explorer_git_cache.rs"]
mod git_cache;
use git_cache::IgnoreCache;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GitStatus {
    Unmodified,
    Modified,
    Renamed,
    Added,
    Deleted,
    Untracked,
    Ignored,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitStatusSummary(u8);

impl GitStatusSummary {
    fn bit(status: GitStatus) -> u8 {
        match status {
            GitStatus::Unmodified => 0,
            GitStatus::Modified => 1 << 0,
            GitStatus::Renamed => 1 << 5,
            GitStatus::Added => 1 << 1,
            GitStatus::Untracked => 1 << 2,
            GitStatus::Deleted => 1 << 3,
            GitStatus::Ignored => 1 << 4,
        }
    }

    fn insert(&mut self, status: GitStatus) {
        self.0 |= Self::bit(status);
    }

    pub(crate) fn contains(self, status: GitStatus) -> bool {
        let bit = Self::bit(status);
        bit != 0 && self.0 & bit != 0
    }

    pub(crate) fn statuses(self) -> impl Iterator<Item = GitStatus> {
        [
            GitStatus::Modified,
            GitStatus::Renamed,
            GitStatus::Added,
            GitStatus::Untracked,
            GitStatus::Deleted,
            GitStatus::Ignored,
        ]
        .into_iter()
        .filter(move |status| self.contains(*status))
    }

    pub(crate) fn primary(self) -> GitStatus {
        [
            GitStatus::Deleted,
            GitStatus::Renamed,
            GitStatus::Added,
            GitStatus::Untracked,
            GitStatus::Modified,
            GitStatus::Ignored,
        ]
        .into_iter()
        .find(|status| self.contains(*status))
        .unwrap_or(GitStatus::Unmodified)
    }

    /// Choose the color from visible changes, so a hidden untracked child
    /// cannot mask a tracked modification's color on its parent directory.
    pub(crate) fn primary_visible(self, visibility: GitBadgeVisibility) -> GitStatus {
        match visibility {
            GitBadgeVisibility::None => GitStatus::Unmodified,
            GitBadgeVisibility::Tracked => {
                Self(self.0 & !Self::bit(GitStatus::Untracked)).primary()
            }
            GitBadgeVisibility::All => self.primary(),
        }
    }
}

impl From<GitStatus> for GitStatusSummary {
    fn from(status: GitStatus) -> Self {
        let mut summary = Self::default();
        summary.insert(status);
        summary
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ExplorerSortMode {
    Name,
    Size,
    Modified,
    Type,
}

impl ExplorerSortMode {
    #[cfg(test)]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Size => "Size",
            Self::Modified => "Date Modified",
            Self::Type => "Type",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
    pub git_status: GitStatus,
    pub git_status_summary: GitStatusSummary,
}

/// Immutable state needed to rebuild the visible Explorer tree on a worker.
pub(crate) struct ExplorerRefreshRequest {
    root: PathBuf,
    directory_cache: DirectoryCache,
    ignore_cache: IgnoreCache,
    exclude_rules: std::sync::Arc<crate::search_paths::ExcludeRules>,
    exclude_patterns: std::sync::Arc<crate::settings::ExcludePatterns>,
    sort_mode: ExplorerSortMode,
    ordering: std::sync::Arc<crate::file_order::FileOrder>,
    expanded_dirs: FxHashSet<PathBuf>,
    find: Option<crate::explorer_find::Query>,
    cancel: Option<crate::background::CancellationToken>,
}

/// Render-ready tree metadata travels with its rows from the Explorer worker.
pub(crate) struct ExplorerRefresh {
    canonical_root: PathBuf,
    entries: Vec<FileEntry>,
    matches: crate::explorer_find::Matches,
    presentation: ExplorerPresentation,
    indices: ExplorerIndices,
    widths: [usize; 3],
}

pub(crate) struct ExplorerPresentation {
    root: PathBuf,
    statuses: Arc<FxHashMap<PathBuf, GitStatusSummary>>,
    untracked: Arc<FxHashSet<PathBuf>>,
    git_enabled: bool,
    show_match_counts: bool,
    collapsed: Option<FxHashSet<PathBuf>>,
}

#[derive(Default)]
struct ExplorerIndices {
    parents: Vec<Option<usize>>,
    paths: FxHashMap<u64, usize>,
}

impl ExplorerIndices {
    fn rebuild(&mut self, entries: &[FileEntry]) {
        self.parents.clear();
        self.parents.reserve(entries.len());
        self.paths.clear();
        self.paths.reserve(entries.len());
        let mut ancestors = Vec::<usize>::new();
        for (index, entry) in entries.iter().enumerate() {
            self.paths
                .entry(FileExplorer::path_key(&entry.path))
                .or_insert(index);
            while ancestors
                .last()
                .is_some_and(|&parent| entries[parent].depth >= entry.depth)
            {
                ancestors.pop();
            }
            self.parents.push(ancestors.last().copied());
            if entry.is_dir {
                ancestors.push(index);
            }
        }
    }
}

impl ExplorerPresentation {
    pub(crate) fn prepare(
        self,
        canonical_root: PathBuf,
        mut entries: Vec<FileEntry>,
        matches: crate::explorer_find::Matches,
    ) -> ExplorerRefresh {
        FileExplorer::decorate_entries(
            &mut entries,
            &self.root,
            &canonical_root,
            &self.statuses,
            &self.untracked,
            self.git_enabled,
        );
        let widths = width::measure_rows(&entries, &matches, self.show_match_counts);
        let mut indices = ExplorerIndices::default();
        indices.rebuild(&entries);
        ExplorerRefresh {
            canonical_root,
            entries,
            matches,
            presentation: self,
            indices,
            widths,
        }
    }
}

impl ExplorerRefresh {
    pub(crate) fn matches_presentation(&self, explorer: &FileExplorer) -> bool {
        let view = &self.presentation;
        view.root == explorer.root
            && Arc::ptr_eq(&view.statuses, &explorer.git_statuses)
            && Arc::ptr_eq(&view.untracked, &explorer.git_untracked_directories)
            && view.git_enabled == explorer.ignore_cache.enabled()
            && view.show_match_counts == !explorer.find.filter
            && view.collapsed.as_ref()
                == explorer
                    .find
                    .filtering()
                    .then_some(&explorer.find.collapsed)
    }

    /// A Git reply or a filter toggle can arrive during the scan. Reuse the
    /// collected tree, applying the latest decorations and projection off-thread.
    pub(crate) fn reprepare(self, presentation: ExplorerPresentation) -> Self {
        let entries = if self.presentation.collapsed != presentation.collapsed {
            presentation
                .collapsed
                .as_ref()
                .and_then(|collapsed| self.matches.filtered_entries(collapsed))
                .unwrap_or(self.entries)
        } else {
            self.entries
        };
        presentation.prepare(self.canonical_root, entries, self.matches)
    }

    pub(crate) fn is_large(&self) -> bool {
        self.entries
            .len()
            .max(self.matches.rows.len())
            .max(self.presentation.statuses.len())
            >= 4096
    }
}

pub struct FileExplorer {
    pub(crate) find: crate::explorer_find::State,
    pub root: PathBuf,
    canonical_root: PathBuf,
    pub entries: Vec<FileEntry>,
    pub selected: usize,
    pub scroll_offset: usize,
    pub(crate) horizontal: width::HorizontalScroll,
    pub visible_height: usize,
    pub git_statuses: Arc<FxHashMap<PathBuf, GitStatusSummary>>,
    git_untracked_directories: Arc<FxHashSet<PathBuf>>,
    pub sort_mode: ExplorerSortMode,
    ordering: std::sync::Arc<crate::file_order::FileOrder>,
    expanded_dirs: FxHashSet<PathBuf>,
    /// File to select after the next asynchronous tree rebuild.
    pending_reveal: Option<PathBuf>,
    /// A tab reveal is centered again once its actual viewport is laid out.
    center_reveal_pending: bool,
    indices: ExplorerIndices,
    directory_cache: DirectoryCache,
    ignore_cache: IgnoreCache,
    exclude_rules: std::sync::Arc<crate::search_paths::ExcludeRules>,
    exclude_patterns: std::sync::Arc<crate::settings::ExcludePatterns>,
}

fn default_exclusions() -> std::sync::Arc<crate::search_paths::ExcludeRules> {
    std::sync::Arc::new(crate::search_paths::ExcludeRules::new(
        &crate::settings::default_files_exclude(),
        &Default::default(),
    ))
}

impl FileExplorer {
    pub(crate) fn presentation(&self) -> ExplorerPresentation {
        ExplorerPresentation {
            root: self.root.clone(),
            statuses: Arc::clone(&self.git_statuses),
            untracked: Arc::clone(&self.git_untracked_directories),
            git_enabled: self.ignore_cache.enabled(),
            show_match_counts: !self.find.filter,
            collapsed: self.find.filtering().then(|| self.find.collapsed.clone()),
        }
    }

    pub(crate) fn set_sort_locale(&mut self, locale: &str) -> bool {
        if self.ordering.locale() == locale {
            return true;
        }
        let Some(ordering) = crate::file_order::FileOrder::new(locale) else {
            return false;
        };
        self.ordering = std::sync::Arc::new(ordering);
        // Directory data is independent of collation. In-flight projections
        // retain their own immutable ordering while sharing the disk snapshot.
        true
    }
    pub(crate) fn set_files_exclude(&mut self, patterns: &crate::settings::ExcludePatterns) {
        if *self.exclude_patterns == *patterns {
            return;
        }
        self.exclude_patterns = std::sync::Arc::new(patterns.clone());
        self.exclude_rules = std::sync::Arc::new(crate::search_paths::ExcludeRules::new(
            patterns,
            &Default::default(),
        ));
    }
    pub(crate) fn insert_remote_placeholder(&mut self, path: PathBuf, name: String, is_dir: bool) {
        if self.find_path(&path).is_some() {
            return;
        }
        let parent = path.parent().unwrap_or(&self.root);
        let (position, depth) = match self.find_path(parent) {
            Some(index) => {
                self.entries[index].expanded = true;
                self.expanded_dirs.insert(parent.to_owned());
                (index + 1, self.entries[index].depth + 1)
            }
            None => (0, 0),
        };
        self.entries.insert(
            position,
            FileEntry {
                path,
                name,
                is_dir,
                depth,
                expanded: false,
                git_status: GitStatus::Unmodified,
                git_status_summary: Default::default(),
            },
        );
        self.rebuild_parent_indices();
        self.selected = position;
        self.ensure_selection_visible();
    }
    pub(crate) fn expanded_snapshot(&self) -> FxHashSet<PathBuf> {
        self.expanded_dirs.clone()
    }
    pub(crate) fn cancel_unloaded_expansions(&mut self, paths: FxHashSet<PathBuf>) {
        for path in paths {
            self.expanded_dirs.remove(&path);
            // Filtered results have a complete local tree and independent
            // collapse state; cancelling an old normal scan must not alter it.
            if !self.find.filtering()
                && let Some(index) = self.find_path(&path)
            {
                self.entries[index].expanded = false;
            }
        }
    }
    pub(crate) fn new(root: PathBuf) -> Self {
        let directory_cache = DirectoryCache::default();
        let canonical_root = root.clone();
        let mut explorer = Self {
            find: Default::default(),
            root,
            canonical_root,
            entries: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            horizontal: Default::default(),
            visible_height: 0,
            git_statuses: Default::default(),
            git_untracked_directories: Default::default(),
            sort_mode: ExplorerSortMode::Name,
            ordering: crate::file_order::FileOrder::system(),
            expanded_dirs: FxHashSet::default(),
            pending_reveal: None,
            center_reveal_pending: false,
            indices: ExplorerIndices::default(),
            directory_cache,
            ignore_cache: IgnoreCache::default(),
            exclude_rules: default_exclusions(),
            exclude_patterns: std::sync::Arc::new(crate::settings::default_files_exclude()),
        };
        explorer.refresh();
        explorer
    }

    /// Construct immediately and let `App::refresh_explorer_async` perform
    /// canonicalization and directory traversal. Used while switching an
    /// already-running workbench to another folder.
    pub(crate) fn new_deferred(root: PathBuf) -> Self {
        Self {
            find: Default::default(),
            canonical_root: root.clone(),
            root,
            entries: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            horizontal: Default::default(),
            visible_height: 0,
            git_statuses: Default::default(),
            git_untracked_directories: Default::default(),
            sort_mode: ExplorerSortMode::Name,
            ordering: crate::file_order::FileOrder::system(),
            expanded_dirs: FxHashSet::default(),
            pending_reveal: None,
            center_reveal_pending: false,
            indices: ExplorerIndices::default(),
            directory_cache: DirectoryCache::default(),
            ignore_cache: IgnoreCache::default(),
            exclude_rules: default_exclusions(),
            exclude_patterns: std::sync::Arc::new(crate::settings::default_files_exclude()),
        }
    }

    pub(crate) fn refresh(&mut self) {
        if self.root.as_os_str().is_empty() {
            self.entries.clear();
            self.git_statuses = Default::default();
            return;
        }
        self.invalidate_directory_cache();
        self.canonical_root = self.directory_cache.canonical_root(&self.root);
        // Collect currently expanded dirs before clearing entries
        self.expanded_dirs.clear();
        for e in &self.entries {
            if e.is_dir && e.expanded {
                self.expanded_dirs.insert(e.path.clone());
            }
        }
        self.entries.clear();
        let root = self.root.clone();
        self.scan_dir(&root, 0, None, None);
        self.ignore_cache
            .mark_ignored(&self.root, &self.canonical_root, &mut self.entries, None);
        self.rebuild_parent_indices();
    }

    pub(crate) fn refresh_request(&self) -> ExplorerRefreshRequest {
        ExplorerRefreshRequest {
            root: self.root.clone(),
            directory_cache: self.directory_cache.clone(),
            ignore_cache: self.ignore_cache.clone(),
            exclude_rules: self.exclude_rules.clone(),
            exclude_patterns: self.exclude_patterns.clone(),
            sort_mode: self.sort_mode,
            ordering: self.ordering.clone(),
            expanded_dirs: self.expanded_dirs.clone(),
            find: self.find.request(),
            cancel: self.find.cancel.clone(),
        }
    }

    pub(crate) fn headless_request(
        &mut self,
        expanded: FxHashSet<PathBuf>,
        sort: ExplorerSortMode,
        find: Option<crate::explorer_find::Query>,
        cancel: crate::background::CancellationToken,
    ) -> ExplorerRefreshRequest {
        self.expanded_dirs = expanded;
        self.sort_mode = sort;
        let mut request = self.refresh_request();
        request.find = find;
        request.cancel = Some(cancel);
        request
    }

    pub(crate) fn build_refresh_entries(
        mut request: ExplorerRefreshRequest,
    ) -> (PathBuf, Vec<FileEntry>, crate::explorer_find::Matches) {
        let root = request.root.clone();
        let canonical_root = request.directory_cache.canonical_root(&root);
        // Typed paths may use a case alias or an alternate native prefix.
        // Resolve these on the worker using the filesystem's actual spelling;
        // matching must still distinguish names on case-sensitive directories.
        if !request
            .cancel
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
            && let Some(query) = request.find.as_mut()
            && let Some(directory) = &query.directory
            && let Ok(canonical) = std::fs::canonicalize(directory)
            && let Ok(relative) = canonical.strip_prefix(&canonical_root)
        {
            query.directory = Some(root.join(relative));
        }
        let mut explorer = Self {
            find: Default::default(),
            root: request.root,
            canonical_root: canonical_root.clone(),
            entries: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            horizontal: Default::default(),
            visible_height: 0,
            // Git decorations are applied from the current UI snapshot when
            // entries arrive. Cloning a potentially huge status map before
            // every folder expansion was both redundant and immediately stale.
            git_statuses: Default::default(),
            git_untracked_directories: Default::default(),
            sort_mode: request.sort_mode,
            ordering: request.ordering,
            expanded_dirs: request.expanded_dirs,
            pending_reveal: None,
            center_reveal_pending: false,
            indices: ExplorerIndices::default(),
            directory_cache: request.directory_cache,
            ignore_cache: request.ignore_cache,
            exclude_rules: request.exclude_rules,
            exclude_patterns: request.exclude_patterns,
        };
        let matcher = request
            .find
            .as_ref()
            .map(crate::explorer_find::NameMatcher::new)
            .transpose();
        let matcher = match matcher {
            Ok(matcher) => matcher,
            Err(error) => {
                // Invalid input does not need a recursive scan. Keep the normal
                // tree in highlight mode; filter mode shows the error without hits.
                if request.find.as_ref().is_some_and(|query| !query.filter) {
                    explorer.scan_dir(&root, 0, None, request.cancel.as_ref());
                    explorer.ignore_cache.mark_ignored(
                        &root,
                        &canonical_root,
                        &mut explorer.entries,
                        request.cancel.as_ref(),
                    );
                }
                return (
                    canonical_root,
                    explorer.entries,
                    crate::explorer_find::Matches {
                        error: Some(error),
                        ..Default::default()
                    },
                );
            }
        };
        explorer.scan_dir(&root, 0, request.find.as_ref(), request.cancel.as_ref());
        let decorate = |entries: &mut [FileEntry]| {
            explorer.ignore_cache.mark_ignored(
                &root,
                &canonical_root,
                entries,
                request.cancel.as_ref(),
            )
        };
        let (entries, matches) = if let Some((query, matcher)) = request.find.zip(matcher) {
            crate::explorer_find::project(
                explorer.entries,
                &query,
                &matcher,
                request.cancel.as_ref(),
                decorate,
            )
        } else {
            decorate(&mut explorer.entries);
            (explorer.entries, Default::default())
        };
        (canonical_root, entries, matches)
    }

    pub(crate) fn invalidate_directory_cache(&self) {
        self.directory_cache.clear();
        self.ignore_cache.invalidate();
    }

    pub(crate) fn invalidate_git_decorations(&self) {
        self.ignore_cache.invalidate();
    }

    pub(crate) fn set_source_control_enabled(&mut self, enabled: bool) {
        if self.ignore_cache.enabled() == enabled {
            return;
        }
        self.ignore_cache.set_enabled(enabled);
        if !enabled {
            self.git_statuses = Default::default();
            self.git_untracked_directories = Default::default();
            self.refresh_visible_git_statuses();
        }
    }

    pub(crate) fn invalidate_directory_paths<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a Path>,
        structural: bool,
    ) {
        // Content-only saves cannot change ignore matching. Collect references,
        // not copies, and cap pending work during large watcher bursts.
        let mut affected = Vec::new();
        self.directory_cache.invalidate_paths(
            paths.into_iter().inspect(|path| {
                if affected.len() <= 1_024
                    && (structural || path.file_name().is_some_and(|name| name == ".gitignore"))
                {
                    affected.push(*path);
                }
            }),
            structural,
        );
        self.ignore_cache.invalidate_paths(affected);
    }

    fn event_path<'a>(&self, path: &'a Path) -> std::borrow::Cow<'a, Path> {
        if self.canonical_root != self.root
            && let Ok(relative) = path.strip_prefix(&self.canonical_root)
        {
            return std::borrow::Cow::Owned(self.root.join(relative));
        }
        std::borrow::Cow::Borrowed(path)
    }

    /// Generic metadata notifications can replace a directory with a file.
    pub(crate) fn changed_path_kind(&self, path: &Path, is_dir: Option<bool>) -> bool {
        let Some(is_dir) = is_dir else {
            return false;
        };
        let normalized = self.event_path(path);
        let path = normalized.as_ref();
        self.indices
            .paths
            .get(&Self::path_key(path))
            .and_then(|&index| self.entries.get(index))
            .is_some_and(|entry| entry.path == path && entry.is_dir != is_dir)
    }

    /// Watch all project paths, but rebuild only listings the tree can display.
    /// Recursive filename searches own a wider scope than collapsed folders.
    pub(crate) fn changed_path_affects_tree(&self, path: &Path, is_dir: Option<bool>) -> bool {
        if self.indices.parents.len() != self.entries.len() {
            return true;
        }
        let normalized = self.event_path(path);
        let path = normalized.as_ref();
        if self.find.open && !self.find.query.is_empty() {
            if self.find.directory.as_ref().is_none_or(|directory| {
                crate::native_paths::strip_prefix(path, directory).is_some()
                    || crate::native_paths::strip_prefix(directory, path).is_some()
                    // Conditional exclusions can hide an ancestor when a
                    // sibling is created or deleted outside the search scope.
                    || (self.exclude_rules.requires_siblings()
                        && path.parent().is_some_and(|parent| crate::native_paths::strip_prefix(directory, parent).is_some()))
            }) { return true; }
            if self.find.filter {
                return false;
            }
        }
        if self.root.starts_with(path) {
            return true;
        }
        // Missing paths are normal here. Interactive lookup's linear fallback
        // would turn a burst of new files into paths × tree rows work.
        if let Some(&index) = self.indices.paths.get(&Self::path_key(path)) {
            let Some(entry) = self.entries.get(index).filter(|entry| entry.path == path) else {
                return true;
            };
            return !(is_dir == Some(true)
                && entry.is_dir
                && !entry.expanded
                && matches!(
                    self.sort_mode,
                    ExplorerSortMode::Name | ExplorerSortMode::Type
                ));
        }
        for parent in path.ancestors().skip(1) {
            let visible = if parent == self.root {
                true
            } else if let Some(&index) = self.indices.paths.get(&Self::path_key(parent)) {
                match self.entries.get(index).filter(|entry| entry.path == parent) {
                    Some(entry) if entry.is_dir => entry.expanded,
                    _ => true,
                }
            } else {
                continue;
            };
            if !visible {
                return false;
            }
            // Conditional sibling rules may require IO. Defer those to the
            // worker; unconditional exclusions can suppress invisible changes.
            return !path
                .ancestors()
                .take_while(|ancestor| *ancestor != parent)
                .any(|ancestor| {
                    self.exclude_rules.excludes_with(
                        &crate::search_paths::Candidate::new(ancestor),
                        &self.root,
                        |_| false,
                    )
                });
        }
        false
    }

    /// A file-only notification can introduce missing ancestor directories.
    pub(crate) fn changed_path_listing(&self, path: &Path) -> Option<PathBuf> {
        let normalized = self.event_path(path);
        let path = normalized.as_ref();
        let mut child = path;
        for parent in path.ancestors().skip(1) {
            if parent == self.root {
                return (child != path).then(|| child.to_path_buf());
            }
            if let Some(&index) = self.indices.paths.get(&Self::path_key(parent))
                && let Some(entry) = self.entries.get(index).filter(|entry| entry.path == parent)
            {
                if !entry.is_dir {
                    return Some(parent.to_path_buf());
                }
                return (child != path).then(|| child.to_path_buf());
            }
            child = parent;
        }
        None
    }

    pub(crate) fn set_directory_watcher_active(&self, active: bool) {
        self.directory_cache.set_watched(active);
        self.ignore_cache.set_watched(active);
    }

    #[cfg(test)]
    pub(crate) fn apply_refresh_entries(
        &mut self,
        canonical_root: PathBuf,
        entries: Vec<FileEntry>,
        matches: crate::explorer_find::Matches,
    ) {
        let entries = if self.find.filtering() {
            matches
                .filtered_entries(&self.find.collapsed)
                .unwrap_or(entries)
        } else {
            entries
        };
        let snapshot = self
            .presentation()
            .prepare(canonical_root, entries, matches);
        self.apply_prepared_refresh(snapshot);
    }

    pub(crate) fn apply_prepared_refresh(
        &mut self,
        mut snapshot: ExplorerRefresh,
    ) -> ExplorerRefresh {
        // A stopped filtered search still displays its last result tree.
        // Ordinary refreshes must not replace it with an unfiltered tree.
        if self.find.stopped && self.find.filtering() {
            return snapshot;
        }
        let selected_path = self
            .entries
            .get(self.selected)
            .map(|entry| entry.path.clone());
        let scroll_anchor = self
            .entries
            .get(self.scroll_offset)
            .filter(|_| self.scroll_offset > 0)
            .map(|entry| entry.path.clone());
        std::mem::swap(&mut self.canonical_root, &mut snapshot.canonical_root);
        if !self.find.stopped {
            std::mem::swap(&mut self.find.results, &mut snapshot.matches);
        } else if !self.find.results.rows.is_empty() {
            snapshot.widths = width::measure_rows(&snapshot.entries, &self.find.results, true);
        }
        std::mem::swap(&mut self.entries, &mut snapshot.entries);
        std::mem::swap(&mut self.indices, &mut snapshot.indices);
        self.find.loading = false;
        self.horizontal
            .install_widths(&self.entries, snapshot.widths);
        let reveal_path = self.pending_reveal.take();
        let revealed = reveal_path
            .as_ref()
            .and_then(|path| self.find_indexed_path(path));
        if reveal_path.is_some() && revealed.is_none() {
            self.center_reveal_pending = false;
        }
        self.selected = revealed
            .or_else(|| {
                selected_path
                    .as_ref()
                    .and_then(|path| self.find_visible_selection(path))
            })
            .unwrap_or_else(|| self.selected.min(self.entries.len().saturating_sub(1)));
        let select_first_match = std::mem::take(&mut self.find.select_first);
        if select_first_match {
            self.select_find_match(false, true);
        }
        if revealed.is_some() || select_first_match {
            self.ensure_selection_visible();
        } else {
            // Background updates must not follow an offscreen selection. Keep
            // the current top entry stable when rows change above the viewport.
            self.scroll_offset = scroll_anchor
                .as_deref()
                .and_then(|path| self.find_indexed_path(path))
                .unwrap_or(self.scroll_offset)
                .min(
                    self.entries
                        .len()
                        .saturating_sub(self.visible_height.max(1)),
                );
        }
        if self.center_reveal_pending {
            self.center_selection();
        }
        snapshot
    }

    /// A filtered folder toggle changes visibility only, not the search results.
    /// Keep background filesystem refreshes independent of these local changes.
    pub(crate) fn rebuild_filtered_entries(&mut self) -> bool {
        if !self.find.filtering() {
            return false;
        }
        let Some(entries) = self.find.results.filtered_entries(&self.find.collapsed) else {
            return false;
        };
        let selected_path = self
            .entries
            .get(self.selected)
            .map(|entry| entry.path.clone());
        self.entries = entries;
        self.rebuild_parent_indices();
        self.refresh_visible_git_statuses();
        self.selected = selected_path
            .as_ref()
            .and_then(|path| self.find_visible_selection(path))
            .unwrap_or_else(|| self.selected.min(self.entries.len().saturating_sub(1)));
        self.ensure_selection_visible();
        true
    }

    pub(crate) fn find_result_folders(&self) -> impl Iterator<Item = &FileEntry> {
        self.entries.iter().filter(|entry| {
            entry.is_dir
                && self
                    .find
                    .results
                    .rows
                    .get(&entry.path)
                    .is_some_and(|row| row.descendants > 0)
        })
    }

    pub(crate) fn find_results_expanded(&self) -> bool {
        self.find.filtering() && self.entries.iter().any(|entry| entry.depth > 0)
    }

    fn find_visible_selection(&self, path: &Path) -> Option<usize> {
        if self.find.filtering() {
            // Collapse All can hide the selection. Select its visible ancestor
            // instead of an unrelated row that happens to occupy its old index.
            path.ancestors()
                .find_map(|path| self.find_indexed_path(path))
        } else {
            self.find_indexed_path(path)
        }
    }

    /// Save the normal tree once; filtered expansion must never leak into it.
    pub(crate) fn prepare_find(&mut self) {
        if self.find.filtering() {
            if self.find.saved_view.is_none() {
                self.find.saved_view = Some(crate::explorer_find::View {
                    entries: std::mem::take(&mut self.entries),
                    selected: self.selected,
                    offset: self.scroll_offset,
                });
            }
            self.entries.clear();
            self.selected = 0;
            self.scroll_offset = 0;
        } else if let Some(view) = self.find.saved_view.take() {
            self.entries = view.entries;
            self.selected = view.selected;
            self.scroll_offset = view.offset;
            self.refresh_visible_git_statuses();
        }
        self.rebuild_parent_indices();
        self.find.results = Default::default();
        self.find.collapsed.clear();
        self.find.loading = self.find.can_search();
        self.find.select_first = self.find.loading;
    }

    pub(crate) fn select_find_match(&mut self, backwards: bool, first: bool) {
        let is_match = |&i: &usize| {
            let entry = &self.entries[i];
            self.find
                .results
                .rows
                .get(&entry.path)
                .is_some_and(|matched| {
                    matched.matched || (!entry.expanded && matched.descendants > 0)
                })
        };
        let end = self.entries.len();
        let next = if first {
            if backwards {
                (0..end).rev().find(is_match)
            } else {
                (0..end).find(is_match)
            }
        } else if backwards {
            let split = self.selected.min(end);
            (0..split).rev().chain((split..end).rev()).find(is_match)
        } else {
            let split = self.selected.saturating_add(1).min(end);
            (split..end).chain(0..split).find(is_match)
        };
        if let Some(index) = next {
            self.selected = index;
            self.ensure_selection_visible();
        }
    }

    pub(crate) fn set_viewport_height(&mut self, height: usize) {
        self.visible_height = height;
        if height > 0
            && self.pending_reveal.is_none()
            && std::mem::take(&mut self.center_reveal_pending)
        {
            self.center_selection();
        }
    }

    fn center_selection(&mut self) {
        if self.visible_height == 0 {
            return;
        }
        self.scroll_offset = self.selected.saturating_sub(self.visible_height / 2);
        self.ensure_selection_visible();
    }

    pub(crate) fn ensure_selection_visible(&mut self) {
        let visible_height = self.visible_height.max(1);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset.saturating_add(visible_height) {
            self.scroll_offset = self.selected.saturating_sub(visible_height - 1);
        }
        self.scroll_offset = self
            .scroll_offset
            .min(self.entries.len().saturating_sub(visible_height));
        // Sticky folders cover the first rows of the scrolled slice. A selected
        // folder is still visible in that header; other covered entries need
        // enough space above them to clear it.
        let sticky = self.sticky_indices(visible_height);
        if self.selected < self.scroll_offset + sticky.len() && !sticky.contains(&self.selected) {
            self.scroll_offset = self
                .selected
                .saturating_sub(Self::sticky_limit(visible_height));
        }
    }

    fn sticky_limit(height: usize) -> usize {
        // Always leave at least one row for tree content.
        5.min(height.saturating_sub(1))
    }

    /// Replace the tree in tests, keeping the parent index in step. Assigning
    /// `entries` directly leaves the index from the folder scanned at startup,
    /// which is used whenever its length happens to match.
    #[cfg(test)]
    pub(crate) fn set_test_entries(&mut self, entries: Vec<FileEntry>) {
        self.entries = entries;
        self.rebuild_parent_indices();
    }

    fn rebuild_parent_indices(&mut self) {
        self.horizontal.invalidate();
        self.indices.rebuild(&self.entries);
    }

    fn path_key(path: &Path) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = rustc_hash::FxHasher::default();
        path.hash(&mut hash);
        hash.finish()
    }

    pub(crate) fn find_path(&self, path: &Path) -> Option<usize> {
        self.find_indexed_path(path)
            .or_else(|| self.entries.iter().position(|entry| entry.path == path))
    }

    fn find_indexed_path(&self, path: &Path) -> Option<usize> {
        let &index = self.indices.paths.get(&Self::path_key(path))?;
        // A fingerprint collision must still use exact lexical-path comparison.
        if self
            .entries
            .get(index)
            .is_some_and(|entry| entry.path == path)
        {
            Some(index)
        } else {
            self.entries.iter().position(|entry| entry.path == path)
        }
    }

    fn parent_index(&self, index: usize) -> Option<usize> {
        if self.indices.parents.len() == self.entries.len() {
            return self.indices.parents.get(index).copied().flatten();
        }
        // Tests/extensions may construct entries directly; normal refreshes
        // always install the index together with the rebuilt tree.
        let depth = self.entries.get(index)?.depth;
        (0..index)
            .rev()
            .find(|&parent| self.entries[parent].is_dir && self.entries[parent].depth < depth)
    }

    pub(crate) fn viewport_offset(&self, height: usize) -> usize {
        self.scroll_offset
            .min(self.entries.len().saturating_sub(height.max(1)))
    }

    /// Ancestor rows pinned over the scrolled slice, from outermost to innermost.
    /// Check each header's own row so a following sibling pushes an old folder
    /// out of the sticky area as soon as its subtree leaves that row.
    pub(crate) fn sticky_indices(&self, height: usize) -> Vec<usize> {
        let offset = self.viewport_offset(height);
        let mut sticky: Vec<usize> = Vec::new();
        if offset == 0 {
            return sticky;
        }
        for row in 0..Self::sticky_limit(height) {
            let index = offset + row;
            let Some(entry) = self.entries.get(index) else {
                break;
            };
            let min_depth = sticky
                .last()
                .map_or(0, |&parent| self.entries[parent].depth + 1);
            if sticky
                .last()
                .is_some_and(|&parent| !entry.path.starts_with(&self.entries[parent].path))
            {
                break;
            }
            let mut ancestor = None;
            let mut parent = self.parent_index(index);
            while let Some(i) = parent {
                let candidate = &self.entries[i];
                if candidate.depth < min_depth {
                    break;
                }
                if candidate.expanded {
                    ancestor = Some(i);
                }
                parent = self.parent_index(i);
            }
            let Some(ancestor) = ancestor else {
                break;
            };
            sticky.push(ancestor);
        }
        sticky
    }

    /// Shared by rendering and pointer handling, including pinned folder rows.
    pub(crate) fn viewport_indices(&self, height: usize) -> Vec<usize> {
        let offset = self.viewport_offset(height);
        let mut rows = self.sticky_indices(height);
        rows.extend(offset + rows.len()..offset.saturating_add(height).min(self.entries.len()));
        rows
    }

    pub(crate) fn entry_at_row(&self, row: usize, height: usize) -> Option<usize> {
        if row >= height {
            return None;
        }
        let sticky = self.sticky_indices(height);
        sticky.get(row).copied().or_else(|| {
            let index = self.viewport_offset(height) + row;
            (index < self.entries.len()).then_some(index)
        })
    }

    fn scan_dir(
        &mut self,
        dir: &Path,
        depth: usize,
        find: Option<&crate::explorer_find::Query>,
        cancel: Option<&crate::background::CancellationToken>,
    ) {
        // Prevent stack overflow from symlink loops or extremely deep directories
        const MAX_DEPTH: usize = 64;
        if depth >= MAX_DEPTH || cancel.is_some_and(|token| token.is_cancelled()) {
            return;
        }
        let sort_mode = self.sort_mode;
        let ordering = self.ordering.clone();
        let cache = self.directory_cache.clone();
        let covered = crate::background::workspace_path_is_watched(&self.root, dir);
        let Some(items) = cache.get_ordered(dir, sort_mode, &ordering, covered, cancel, || {
            let items: Vec<_> = match std::fs::read_dir(dir) {
                Ok(entries) => entries
                    .take_while(|_| !cancel.is_some_and(|token| token.is_cancelled()))
                    .filter_map(Result::ok)
                    .filter_map(|e| {
                        let name = e.file_name();
                        if crate::fs_ops::is_copy_temporary_name(&name)
                            || name.to_str().is_some_and(|name| {
                                name.starts_with(crate::formatters::TEMP_DIR_PREFIX)
                            })
                        {
                            return None;
                        }
                        let ft = e.file_type().ok()?;
                        // Treat symlink dirs as files to prevent recursion loops
                        let is_dir = ft.is_dir() && !ft.is_symlink();
                        // Size/date sorting used to call metadata from inside the
                        // comparator, causing O(n log n) filesystem requests. Read
                        // each key once before sorting instead.
                        let metadata = matches!(
                            sort_mode,
                            ExplorerSortMode::Size | ExplorerSortMode::Modified
                        )
                        .then(|| e.metadata().ok())
                        .flatten();
                        let size = metadata.as_ref().map(std::fs::Metadata::len).unwrap_or(0);
                        let modified = metadata
                            .as_ref()
                            .and_then(|metadata| metadata.modified().ok())
                            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                        // Keep the original name for locale-aware comparisons.
                        let path = e.path();
                        let name_key = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        Some((path, is_dir, size, modified, name_key))
                    })
                    .collect(),
                Err(_) => return None,
            };

            Some(items)
        }) else {
            return;
        };

        let fold_names = cfg!(any(windows, target_os = "macos"));
        let siblings = self.exclude_rules.requires_siblings().then(|| {
            items
                .iter()
                .map(|(path, _, _, _, name)| {
                    if fold_names {
                        std::ffi::OsStr::new(name)
                    } else {
                        path.file_name().unwrap_or_default()
                    }
                })
                .collect::<std::collections::HashSet<_>>()
        });
        for (path, is_dir, _, _, _) in items.iter() {
            if self.exclude_rules.excludes_with(
                &crate::search_paths::Candidate::new(path),
                &self.root,
                |sibling| {
                    siblings.as_ref().is_some_and(|names| {
                        let name = sibling.file_name().unwrap_or_default();
                        if fold_names {
                            names.contains(std::ffi::OsStr::new(
                                &name.to_string_lossy().to_lowercase(),
                            ))
                        } else {
                            names.contains(name)
                        }
                    })
                },
            ) {
                continue;
            }
            let path = path.clone();
            let is_dir = *is_dir;
            if cancel.is_some_and(|token| token.is_cancelled()) {
                return;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("?")
                .to_string();

            let already_expanded = is_dir && self.expanded_dirs.contains(&path);

            let git_status_summary = Self::git_status_summary_for_path(
                &self.git_statuses,
                &self.git_untracked_directories,
                &self.root,
                &self.canonical_root,
                &path,
            );
            let git_status = git_status_summary.primary();
            // Search only the selected subtree and the ancestors needed to
            // reach it. Highlight mode also retains the normally expanded tree.
            let search_directory = find.is_some_and(|query| query.searches_directory(&path));
            let recurse = (is_dir
                && (search_directory
                    || (already_expanded && find.is_none_or(|query| !query.filter))))
            .then(|| path.clone());

            self.entries.push(FileEntry {
                path,
                name,
                is_dir,
                depth,
                expanded: already_expanded,
                git_status,
                git_status_summary,
            });

            // Visit expanded folders or the recursive search scope.
            if let Some(path) = recurse {
                self.scan_dir(&path, depth + 1, find, cancel);
            }
        }
    }

    pub(crate) fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
            self.ensure_selection_visible();
        }
    }

    pub(crate) fn move_down(&mut self) {
        if !self.entries.is_empty() && self.selected < self.entries.len() - 1 {
            self.selected += 1;
            self.ensure_selection_visible();
        }
    }

    pub(crate) fn scroll_up(&mut self, amount: usize) {
        self.scroll_offset = self.scroll_offset.saturating_sub(amount);
    }

    pub(crate) fn scroll_down(&mut self, amount: usize) {
        let max = self
            .entries
            .len()
            .saturating_sub(self.visible_height.max(1));
        self.scroll_offset = (self.scroll_offset + amount).min(max);
    }

    #[cfg(test)]
    pub(crate) fn toggle_or_open(&mut self) -> Option<PathBuf> {
        let (path, tree_changed) = self.toggle_or_open_deferred();
        if tree_changed {
            self.refresh();
        }
        path
    }

    /// Update expansion state without touching the filesystem. The caller can
    /// immediately return to the event loop and queue an asynchronous refresh.
    pub(crate) fn toggle_or_open_deferred(&mut self) -> (Option<PathBuf>, bool) {
        if self.entries.is_empty() {
            return (None, false);
        }

        let entry = &self.entries[self.selected];
        let path = entry.path.clone();
        let is_dir = entry.is_dir;

        if is_dir {
            // Toggle expansion
            let was_expanded = self.entries[self.selected].expanded;
            self.entries[self.selected].expanded = !was_expanded;

            // Update expanded_dirs incrementally
            if self.find.filtering() {
                if was_expanded {
                    self.find.collapsed.insert(path.clone());
                } else {
                    self.find.collapsed.remove(&path);
                }
            } else if was_expanded {
                self.expanded_dirs.remove(&path);
            } else {
                self.expanded_dirs.insert(path.clone());
            }

            if was_expanded {
                self.remove_collapsed_descendants(self.selected);
            }

            (None, true)
        } else {
            (Some(path), false)
        }
    }

    #[cfg(test)]
    pub(crate) fn collapse_current(&mut self) {
        if self.collapse_current_deferred() {
            self.refresh();
        }
    }

    /// Collapse expansion state or move selection to the parent without any
    /// directory reads. Returns whether the visible tree needs rebuilding.
    pub(crate) fn collapse_current_deferred(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }

        let entry = &self.entries[self.selected];
        if entry.is_dir && entry.expanded {
            let path = entry.path.clone();
            if self.find.filtering() {
                self.find.collapsed.insert(path);
            } else {
                self.expanded_dirs.remove(&path);
            }
            self.entries[self.selected].expanded = false;
            self.remove_collapsed_descendants(self.selected);
            true
        } else {
            // Navigate to parent directory
            if let Some(parent) = self.parent_index(self.selected) {
                self.selected = parent;
            }
            self.ensure_selection_visible();
            false
        }
    }

    #[cfg(test)]
    pub(crate) fn collapse_all(&mut self) {
        if self.collapse_all_deferred() {
            self.refresh();
        }
    }

    pub(crate) fn collapse_all_deferred(&mut self) -> bool {
        if self.find.filtering() {
            let changed = self.entries.iter().any(|e| e.is_dir && e.expanded);
            let tree = self
                .find
                .results
                .filtered_tree
                .as_ref()
                .unwrap_or(&self.entries);
            self.find
                .collapsed
                .extend(tree.iter().filter(|e| e.is_dir).map(|e| e.path.clone()));
            for entry in &mut self.entries {
                entry.expanded = false;
            }
            self.scroll_offset = 0;
            return changed;
        }
        let changed = !self.expanded_dirs.is_empty();
        self.expanded_dirs.clear();
        for entry in &mut self.entries {
            entry.expanded = false;
        }
        let selected_root = self
            .entries
            .get(self.selected)
            .and_then(|entry| {
                self.entries[..=self.selected]
                    .iter()
                    .rfind(|root| root.depth == 0 && entry.path.starts_with(&root.path))
            })
            .map(|entry| entry.path.clone());
        self.entries.retain(|entry| entry.depth == 0);
        self.rebuild_parent_indices();
        self.selected = selected_root
            .as_deref()
            .and_then(|path| self.find_path(path))
            .unwrap_or(0);
        self.scroll_offset = 0;
        changed
    }

    /// Collapse is a local tree projection, independent of disk/SSH latency.
    /// Keep sibling rows and path indices aligned while a refresh is pending.
    fn remove_collapsed_descendants(&mut self, index: usize) {
        let depth = self.entries[index].depth;
        let count = self.entries[index + 1..]
            .iter()
            .take_while(|entry| entry.depth > depth)
            .count();
        if count != 0 {
            self.entries.drain(index + 1..index + 1 + count);
            self.rebuild_parent_indices();
            self.ensure_selection_visible();
        }
    }

    pub(crate) fn select_path(&mut self, target: &Path) {
        // A search result can be inside ancestors absent from the normal tree.
        // Record the complete chain before scanning, not just cached entries.
        self.expanded_dirs.extend(
            self.entries
                .iter()
                .filter(|entry| entry.is_dir && entry.expanded)
                .map(|entry| entry.path.clone()),
        );
        self.expand_ancestors(target);
        self.pending_reveal = None;
        self.center_reveal_pending = false;
        self.entries.clear();
        let root = self.root.clone();
        self.scan_dir(&root, 0, None, None);
        self.ignore_cache
            .mark_ignored(&self.root, &self.canonical_root, &mut self.entries, None);
        self.rebuild_parent_indices();
        if let Some(pos) = self.find_path(target) {
            self.selected = pos;
            self.ensure_selection_visible();
        }
    }

    fn git_status_summary_for_path(
        statuses: &FxHashMap<PathBuf, GitStatusSummary>,
        directories: &FxHashSet<PathBuf>,
        root: &Path,
        canonical_root: &Path,
        path: &Path,
    ) -> GitStatusSummary {
        statuses
            .get(path)
            .copied()
            .or_else(|| {
                if statuses.is_empty() || root == canonical_root {
                    return None;
                }
                path.strip_prefix(root)
                    .ok()
                    .and_then(|relative| statuses.get(&canonical_root.join(relative)).copied())
            })
            .or_else(|| {
                if directories.is_empty() {
                    return None;
                }
                let canonical = path
                    .strip_prefix(root)
                    .ok()
                    .map(|path| canonical_root.join(path));
                (path.ancestors().any(|path| directories.contains(path))
                    || canonical.as_ref().is_some_and(|path| {
                        path.ancestors().any(|path| directories.contains(path))
                    }))
                .then(|| GitStatus::Untracked.into())
            })
            .unwrap_or_default()
    }

    fn insert_git_status(
        statuses: &mut FxHashMap<PathBuf, GitStatusSummary>,
        path: &Path,
        status: GitStatus,
    ) -> bool {
        // Every inserted status is propagated to all ancestors. Encountering
        // it again therefore proves the rest of this ancestor walk is done.
        if statuses
            .get(path)
            .is_some_and(|summary| summary.contains(status))
        {
            return false;
        }
        statuses
            .entry(path.to_path_buf())
            .or_default()
            .insert(status);
        true
    }

    fn refresh_visible_git_statuses(&mut self) {
        self.horizontal.invalidate();
        Self::decorate_entries(
            &mut self.entries,
            &self.root,
            &self.canonical_root,
            &self.git_statuses,
            &self.git_untracked_directories,
            self.ignore_cache.enabled(),
        );
    }

    fn decorate_entries(
        entries: &mut [FileEntry],
        root: &Path,
        canonical_root: &Path,
        statuses: &FxHashMap<PathBuf, GitStatusSummary>,
        untracked: &FxHashSet<PathBuf>,
        enabled: bool,
    ) {
        for entry in entries {
            // Ignore state belongs to the Explorer snapshot. Git's change list
            // omits these paths and must not erase their cached decoration.
            let ignored = enabled && entry.git_status_summary.contains(GitStatus::Ignored);
            entry.git_status_summary = Self::git_status_summary_for_path(
                statuses,
                untracked,
                root,
                canonical_root,
                &entry.path,
            );
            if ignored {
                entry.git_status_summary.0 &= !GitStatusSummary::bit(GitStatus::Untracked);
                entry.git_status_summary.insert(GitStatus::Ignored);
            }
            entry.git_status = entry.git_status_summary.primary();
        }
    }

    pub(crate) fn root_git_status_summary(&self) -> GitStatusSummary {
        Self::git_status_summary_for_path(
            &self.git_statuses,
            &self.git_untracked_directories,
            &self.root,
            &self.canonical_root,
            &self.root,
        )
    }

    /// Single-repository adapter for fixtures; runtime combines all repositories.
    #[cfg(test)]
    pub(crate) fn apply_git_status_changes<'a>(
        &mut self,
        workdir: Option<&Path>,
        changes: impl IntoIterator<Item = (&'a str, char)>,
    ) {
        let workdir = workdir.unwrap_or(&self.canonical_root).to_owned();
        self.apply_git_repository_changes(
            changes
                .into_iter()
                .map(|(path, status)| (workdir.as_path(), path, status, false)),
        );
    }

    /// Combine repository snapshots in one pass without allocating temporary
    /// absolute path strings or clearing another project's decorations.
    pub(crate) fn apply_git_repository_changes<'a>(
        &mut self,
        changes: impl IntoIterator<Item = (&'a Path, &'a str, char, bool)>,
    ) {
        if !self.ignore_cache.enabled() {
            return;
        }
        let mut statuses = FxHashMap::default();
        let mut untracked = FxHashSet::default();

        for (workdir, relative_path, marker, directory) in changes {
            let status = match marker {
                'A' => GitStatus::Added,
                'D' => GitStatus::Deleted,
                '?' => GitStatus::Untracked,
                'M' => GitStatus::Modified,
                'R' => GitStatus::Renamed,
                _ => continue,
            };
            let full_path = workdir.join(relative_path);
            if directory && marker == '?' {
                untracked.insert(full_path.clone());
            }

            // A path may have both staged and unstaged records. Keep every
            // distinct state so mixed directory decorations tell the full story.
            // Bubble every distinct descendant status up through each visible
            // ancestor by walking the Git path itself. This also works when the
            // repository root is above or below the Explorer workspace root.
            // It is computed once per background refresh, so drawing remains a
            // constant-time lookup per entry.
            for path in full_path.ancestors() {
                if !Self::insert_git_status(&mut statuses, path, status) {
                    break;
                }
            }
        }

        if self.root != self.canonical_root {
            // Add alternate spellings after propagation. An alias can equal a
            // yet-unvisited ancestor (notably for roots containing `..`), so
            // adding it during the walk would invalidate the early-stop proof.
            let aliases: Vec<_> = statuses
                .iter()
                .filter_map(|(path, summary)| {
                    path.strip_prefix(&self.canonical_root)
                        .ok()
                        .map(|relative| self.root.join(relative))
                        .or_else(|| {
                            path.strip_prefix(&self.root)
                                .ok()
                                .map(|relative| self.canonical_root.join(relative))
                        })
                        .map(|path| (path, *summary))
                })
                .collect();
            for (path, summary) in aliases {
                statuses.entry(path).or_default().0 |= summary.0;
            }
        }

        let same_untracked = *self.git_untracked_directories == untracked;
        if *self.git_statuses == statuses && same_untracked {
            return;
        }
        let previous = std::mem::replace(&mut self.git_statuses, Arc::new(statuses));
        if !same_untracked {
            self.git_untracked_directories = Arc::new(untracked);
        }
        if same_untracked
            && self.indices.parents.len() == self.entries.len()
            && previous.len() + self.git_statuses.len() <= self.entries.len() / 4
        {
            self.refresh_changed_git_rows(&previous);
        } else {
            self.refresh_visible_git_statuses();
        }
    }

    fn refresh_changed_git_rows(&mut self, previous: &FxHashMap<PathBuf, GitStatusSummary>) {
        let statuses = Arc::clone(&self.git_statuses);
        let paths = previous
            .iter()
            .filter(|(path, status)| statuses.get(*path) != Some(*status))
            .map(|(path, _)| path)
            .chain(statuses.keys().filter(|path| !previous.contains_key(*path)));
        for path in paths {
            let Some(index) = self.find_indexed_path(path) else {
                continue;
            };
            let entry = &mut self.entries[index];
            let widths = width::measure_row(entry, &self.find.results, !self.find.filter);
            Self::decorate_entries(
                std::slice::from_mut(entry),
                &self.root,
                &self.canonical_root,
                &statuses,
                &self.git_untracked_directories,
                true,
            );
            self.horizontal.update_widths(
                widths,
                width::measure_row(entry, &self.find.results, !self.find.filter),
            );
        }
    }

    /// Calculate the destination directory for a drag-drop operation.
    /// If the target is a directory, files are dropped into it.
    /// If the target is a file, files are dropped into its parent directory.
    pub(crate) fn calc_drop_dest_dir(target: &FileEntry) -> PathBuf {
        if target.is_dir {
            target.path.clone()
        } else {
            target.path.parent().unwrap_or(&target.path).to_path_buf()
        }
    }

    /// Check whether a drag-drop move is valid.
    /// Returns false if:
    /// - Source is already in the destination directory (no-op move)
    /// - Destination is inside the source (would create a cycle for directories)
    pub(crate) fn is_valid_move(drag_path: &Path, dest_dir: &Path) -> bool {
        drag_path.parent() != Some(dest_dir) && !dest_dir.starts_with(drag_path)
    }

    /// Record a file to reveal after the worker rebuilds the tree. This method
    /// performs no filesystem I/O and is safe to call from the render loop.
    pub(crate) fn reveal_file_deferred(&mut self, file_path: &Path) -> bool {
        self.center_reveal_pending = false;
        if let Some(position) = self.find_path(file_path) {
            self.pending_reveal = None;
            self.selected = position;
            self.ensure_selection_visible();
            return false;
        }
        // An automatic editor reveal must not clear the query or repeatedly
        // rebuild a filtered tree that intentionally excludes this file.
        if self.find.filtering() {
            return false;
        }

        // Opening/revealing a known path can precede its create notification.
        // Refresh missing ancestors, but reuse listings for cached closed folders.
        let missing: Vec<_> = file_path
            .ancestors()
            .take_while(|path| *path != self.root && path.starts_with(&self.root))
            .take_while(|path| !self.directory_cache.contains_path(path, self.sort_mode))
            .collect();
        self.directory_cache.invalidate_paths(missing, true);

        self.expand_ancestors(file_path);
        self.pending_reveal = Some(file_path.to_path_buf());
        true
    }

    pub(crate) fn expand_ancestors(&mut self, path: &Path) {
        self.expanded_dirs.extend(
            path.ancestors()
                .skip(1)
                .take_while(|parent| *parent != self.root && parent.starts_with(&self.root))
                .map(Path::to_path_buf),
        );
    }

    pub(crate) fn reveal_directory_deferred(&mut self, path: &Path) -> bool {
        let expanded = self.expanded_dirs.insert(path.to_owned());
        let refresh = self.reveal_file_centered_deferred(path);
        expanded || refresh
    }

    pub(crate) fn is_reveal_pending(&self, path: &Path) -> bool {
        self.pending_reveal.as_deref() == Some(path)
    }

    pub(crate) fn cancel_pending_reveal(&mut self, path: &Path) {
        if self.is_reveal_pending(path) {
            self.pending_reveal = None;
            self.center_reveal_pending = false;
        }
    }

    pub(crate) fn reveal_file_centered_deferred(&mut self, file_path: &Path) -> bool {
        // Check the rendered rows before revealing scrolls the selection into
        // view. Visible files must stay put so a preview click can be repeated.
        let already_visible = self.find_path(file_path).is_some_and(|position| {
            self.viewport_indices(self.visible_height)
                .contains(&position)
        });
        let refresh = self.reveal_file_deferred(file_path);
        if already_visible {
            return refresh;
        }
        if self.pending_reveal.as_deref() == Some(file_path) {
            self.center_reveal_pending = true;
        } else if self
            .entries
            .get(self.selected)
            .is_some_and(|entry| entry.path == file_path)
        {
            self.center_reveal_pending = true;
            self.center_selection();
        }
        refresh
    }
}

#[cfg(test)]
#[path = "explorer_io_tests.rs"]
mod io_tests;

#[cfg(test)]
#[path = "explorer_git_tests.rs"]
mod git_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Build a FileExplorer with manually set entries (no filesystem needed).
    fn make_explorer(entries: Vec<FileEntry>) -> FileExplorer {
        let mut explorer = FileExplorer {
            find: Default::default(),
            root: PathBuf::from("/project"),
            canonical_root: PathBuf::from("/project"),
            entries,
            selected: 0,
            scroll_offset: 0,
            horizontal: Default::default(),
            visible_height: 5,
            git_statuses: Default::default(),
            git_untracked_directories: Default::default(),
            sort_mode: ExplorerSortMode::Name,
            ordering: crate::file_order::FileOrder::system(),
            expanded_dirs: FxHashSet::default(),
            pending_reveal: None,
            center_reveal_pending: false,
            indices: ExplorerIndices::default(),
            directory_cache: DirectoryCache::default(),
            ignore_cache: IgnoreCache::default(),
            exclude_rules: default_exclusions(),
            exclude_patterns: std::sync::Arc::new(crate::settings::default_files_exclude()),
        };
        explorer.rebuild_parent_indices();
        explorer
    }

    #[test]
    fn prepared_tree_can_be_reprojected_after_git_and_filter_changes() {
        let root = PathBuf::from("/project");
        let folder = FileEntry {
            path: root.join("folder"),
            name: "folder".into(),
            is_dir: true,
            depth: 0,
            expanded: true,
            git_status: GitStatus::Unmodified,
            git_status_summary: Default::default(),
        };
        let file = FileEntry {
            path: folder.path.join("広い-file.rs"),
            name: "広い-file.rs".into(),
            is_dir: false,
            depth: 1,
            expanded: false,
            git_status: GitStatus::Unmodified,
            git_status_summary: Default::default(),
        };
        let mut explorer = make_explorer(vec![folder.clone(), file.clone()]);
        explorer.find.open = true;
        explorer.find.filter = true;
        explorer.find.query = "file".into();
        let initial = explorer.presentation().prepare(
            root.clone(),
            vec![folder.clone(), file],
            crate::explorer_find::Matches {
                filtered_tree: Some(explorer.entries.clone()),
                ..Default::default()
            },
        );
        assert!(initial.matches_presentation(&explorer));

        explorer.find.collapsed.insert(folder.path.clone());
        explorer.apply_git_status_changes(Some(&root), [("folder/広い-file.rs", 'M')]);
        assert!(!initial.matches_presentation(&explorer));
        let latest = initial.reprepare(explorer.presentation());
        assert!(latest.matches_presentation(&explorer));
        explorer.apply_prepared_refresh(latest);
        assert_eq!(explorer.entries.len(), 1);
        assert!(!explorer.entries[0].expanded);
        assert_eq!(explorer.entries[0].git_status, GitStatus::Modified);
        assert_eq!(explorer.find_indexed_path(&folder.path), Some(0));
        assert_eq!(
            explorer.content_width(GitBadgeVisibility::All),
            explorer.row_width(&explorer.entries[0], GitBadgeVisibility::All)
        );
    }

    #[test]
    fn sparse_git_changes_keep_the_expanded_tree_width_current() {
        let entries = (0..128)
            .map(|index| {
                let name = if index == 64 {
                    "the-widest-filename".into()
                } else {
                    format!("file-{index}")
                };
                FileEntry {
                    path: Path::new("/project").join(&name),
                    name,
                    is_dir: false,
                    depth: 0,
                    expanded: false,
                    git_status: GitStatus::Unmodified,
                    git_status_summary: Default::default(),
                }
            })
            .collect();
        let mut explorer = make_explorer(entries);
        let width = explorer.content_width(GitBadgeVisibility::All);
        explorer.apply_git_status_changes(None, [("the-widest-filename", 'M')]);
        assert_eq!(explorer.entries[64].git_status, GitStatus::Modified);
        assert_eq!(explorer.content_width(GitBadgeVisibility::All), width + 2);
        explorer.apply_git_status_changes(None, []);
        assert_eq!(explorer.entries[64].git_status, GitStatus::Unmodified);
        assert_eq!(explorer.content_width(GitBadgeVisibility::All), width);
    }

    /// Frozen original propagation: visit every ancestor and insert both
    /// lexical spellings immediately, even when this repeats completed work.
    fn reference_git_statuses(
        root: &Path,
        canonical: &Path,
        workdir: &Path,
        changes: &[(String, char)],
    ) -> FxHashMap<PathBuf, GitStatusSummary> {
        let mut statuses = FxHashMap::<PathBuf, GitStatusSummary>::default();
        reference_apply_git_statuses(&mut statuses, root, canonical, workdir, changes);
        statuses
    }

    fn reference_apply_git_statuses(
        statuses: &mut FxHashMap<PathBuf, GitStatusSummary>,
        root: &Path,
        canonical: &Path,
        workdir: &Path,
        changes: &[(String, char)],
    ) {
        statuses.clear();
        for (relative, marker) in changes {
            let status = match marker {
                'A' => GitStatus::Added,
                'D' => GitStatus::Deleted,
                '?' => GitStatus::Untracked,
                'M' => GitStatus::Modified,
                'R' => GitStatus::Renamed,
                _ => continue,
            };
            let full = workdir.join(relative);
            for path in full.ancestors() {
                statuses
                    .entry(path.to_path_buf())
                    .or_default()
                    .insert(status);
                let alias = path
                    .strip_prefix(canonical)
                    .ok()
                    .map(|p| root.join(p))
                    .or_else(|| path.strip_prefix(root).ok().map(|p| canonical.join(p)));
                if let Some(alias) = alias {
                    statuses.entry(alias).or_default().insert(status);
                }
            }
        }
    }

    #[test]
    fn git_status_ancestor_deduplication_matches_original_with_aliases_and_mixed_states() {
        let mut changes: Vec<_> = (0..250)
            .map(|index| {
                (
                    format!("src/package-{}/nested/file-{index}.rs", index % 13),
                    ['A', 'D', '?', 'M', 'R', '!'][index % 6],
                )
            })
            .collect();
        changes.extend([
            ("src/package-0/nested/file-0.rs".into(), 'M'),
            ("src/package-0/nested/file-0.rs".into(), '?'),
            ("src/package-0/nested".into(), 'A'),
            ("../outside/path.txt".into(), 'D'),
            ("src".into(), 'R'),
        ]);
        for (root, canonical) in [
            ("/repo", "/repo"),
            ("/repo/nested/..", "/repo"),
            ("/workspace", "/canonical/workspace"),
            ("/repo/src", "/canonical/repo/src"),
        ] {
            for workdir in [root, canonical, "/repo", "/repo/src/deeper"] {
                for reversed in [false, true] {
                    if reversed {
                        changes.reverse();
                    }
                    let mut explorer = FileExplorer::new_deferred(PathBuf::from(root));
                    explorer.canonical_root = PathBuf::from(canonical);
                    explorer.apply_git_status_changes(
                        Some(Path::new(workdir)),
                        changes
                            .iter()
                            .map(|(path, marker)| (path.as_str(), *marker)),
                    );
                    assert_eq!(
                        *explorer.git_statuses,
                        reference_git_statuses(
                            Path::new(root),
                            Path::new(canonical),
                            Path::new(workdir),
                            &changes
                        ),
                        "root={root} canonical={canonical} workdir={workdir}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "manual comparative release benchmark"]
    fn benchmark_shared_explorer_git_ancestors() {
        let root = Path::new("/workspace");
        let canonical = Path::new("/canonical/workspace");
        let changes: Vec<_> = (0..20_000)
            .map(|index| {
                (
                    format!("src/packages/shared/deep/tree/modules/component/file-{index}.rs"),
                    'M',
                )
            })
            .collect();
        let expected = reference_git_statuses(root, canonical, canonical, &changes);
        let mut explorer = FileExplorer::new_deferred(root.to_path_buf());
        explorer.canonical_root = canonical.to_path_buf();
        let mut original = expected.clone();
        let mut samples = [Vec::new(), Vec::new()];
        for sample in 0..7 {
            for optimized in [sample % 2 == 0, sample % 2 != 0] {
                let started = std::time::Instant::now();
                let actual = if optimized {
                    explorer.apply_git_status_changes(
                        Some(canonical),
                        changes
                            .iter()
                            .map(|(path, marker)| (path.as_str(), *marker)),
                    );
                    explorer.git_statuses.as_ref()
                } else {
                    reference_apply_git_statuses(
                        &mut original,
                        root,
                        canonical,
                        canonical,
                        &changes,
                    );
                    samples[0].push(started.elapsed());
                    assert_eq!(std::hint::black_box(&original), &expected);
                    continue;
                };
                samples[1].push(started.elapsed());
                assert_eq!(std::hint::black_box(actual), &expected);
            }
        }
        samples.iter_mut().for_each(|samples| samples.sort());
        eprintln!(
            "Explorer 20,000 changed files sharing eight ancestors: original={:?}, deduplicated={:?}",
            samples[0][3], samples[1][3]
        );
    }

    fn dir_entry(path: &str, name: &str, depth: usize) -> FileEntry {
        FileEntry {
            path: PathBuf::from(path),
            name: name.to_string(),
            is_dir: true,
            depth,
            expanded: false,
            git_status: GitStatus::Unmodified,
            git_status_summary: GitStatusSummary::default(),
        }
    }

    fn file_entry(path: &str, name: &str, depth: usize) -> FileEntry {
        FileEntry {
            path: PathBuf::from(path),
            name: name.to_string(),
            is_dir: false,
            depth,
            expanded: false,
            git_status: GitStatus::Unmodified,
            git_status_summary: GitStatusSummary::default(),
        }
    }

    fn reference_sticky_indices(explorer: &FileExplorer, height: usize) -> Vec<usize> {
        let offset = explorer.viewport_offset(height);
        let mut sticky: Vec<usize> = Vec::new();
        if offset == 0 {
            return sticky;
        }
        for row in 0..FileExplorer::sticky_limit(height) {
            let index = offset + row;
            let Some(entry) = explorer.entries.get(index) else {
                break;
            };
            let min_depth = sticky
                .last()
                .map_or(0, |&parent| explorer.entries[parent].depth + 1);
            if sticky
                .last()
                .is_some_and(|&parent| !entry.path.starts_with(&explorer.entries[parent].path))
            {
                break;
            }
            let mut depth = entry.depth;
            let mut ancestor = None;
            for i in (0..index).rev() {
                if depth <= min_depth {
                    break;
                }
                let parent = &explorer.entries[i];
                if parent.depth < depth {
                    depth = parent.depth;
                    if parent.is_dir && parent.expanded {
                        ancestor = Some(i);
                    }
                }
            }
            let Some(ancestor) = ancestor else {
                break;
            };
            sticky.push(ancestor);
        }
        sticky
    }

    fn wide_explorer(count: usize) -> FileExplorer {
        let mut root = dir_entry("/project/wide", "wide", 0);
        root.expanded = true;
        let mut entries = vec![root];
        entries.extend(
            (0..count)
                .map(|index| file_entry(&format!("/project/wide/file-{index}.rs"), "file.rs", 1)),
        );
        make_explorer(entries)
    }

    fn reference_find_next(explorer: &FileExplorer, backwards: bool, first: bool) -> Option<usize> {
        let matches: Vec<_> = explorer
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                explorer
                    .find
                    .results
                    .rows
                    .get(&entry.path)
                    .filter(|matched| {
                        matched.matched || (!entry.expanded && matched.descendants > 0)
                    })
                    .map(|_| i)
            })
            .collect();
        if first {
            if backwards {
                matches.last()
            } else {
                matches.first()
            }
        } else if backwards {
            matches
                .iter()
                .rev()
                .find(|&&i| i < explorer.selected)
                .or_else(|| matches.last())
        } else {
            matches
                .iter()
                .find(|&&i| i > explorer.selected)
                .or_else(|| matches.first())
        }
        .copied()
    }

    #[test]
    fn find_navigation_matches_full_scan_for_wrapping_collapsed_folders_and_no_hits() {
        let mut explorer = wide_explorer(40);
        for stride in [1, 3, 11, 100] {
            explorer.find.results.rows.clear();
            for (i, entry) in explorer.entries.iter().enumerate() {
                explorer.find.results.rows.insert(
                    entry.path.clone(),
                    crate::explorer_find::Match {
                        matched: i > 0 && i % stride == 0,
                        descendants: usize::from(i == 0),
                        ..Default::default()
                    },
                );
            }
            for expanded in [true, false] {
                explorer.entries[0].expanded = expanded;
                for selected in (0..45).chain([usize::MAX]) {
                    for backwards in [false, true] {
                        for first in [false, true] {
                            explorer.selected = selected;
                            let expected = reference_find_next(&explorer, backwards, first)
                                .unwrap_or(selected);
                            explorer.select_find_match(backwards, first);
                            assert_eq!(explorer.selected, expected);
                        }
                    }
                }
            }
        }
        explorer.entries.clear();
        explorer.select_find_match(false, true);
    }

    #[test]
    #[ignore = "comparative optimized benchmark of Explorer result navigation"]
    fn benchmark_explorer_find_navigation() {
        let mut explorer = wide_explorer(50_000);
        explorer.visible_height = 40;
        for entry in &explorer.entries {
            explorer.find.results.rows.insert(
                entry.path.clone(),
                crate::explorer_find::Match {
                    matched: true,
                    ..Default::default()
                },
            );
        }
        let mut samples = [Vec::new(), Vec::new()];
        for round in 0..7 {
            for fast in [round % 2 == 0, round % 2 != 0] {
                explorer.selected = 0;
                let started = std::time::Instant::now();
                for step in 0..300 {
                    if fast {
                        explorer.select_find_match(step % 3 == 0, false);
                    } else {
                        explorer.selected =
                            reference_find_next(&explorer, step % 3 == 0, false).unwrap();
                        explorer.ensure_selection_visible();
                    }
                    std::hint::black_box(explorer.selected);
                }
                samples[usize::from(fast)].push(started.elapsed() / 300);
            }
        }
        for times in &mut samples {
            times.sort();
        }
        eprintln!(
            "Explorer next match / 50k rows: scan={:?} indexed={:?}",
            samples[0][3], samples[1][3]
        );
    }

    #[test]
    fn indexed_sticky_ancestors_match_reference_across_wide_tree() {
        let mut explorer = wide_explorer(10_000);
        for height in [0, 1, 2, 5, 20] {
            for offset in [0, 1, 2, 100, 9_990, 10_000] {
                explorer.scroll_offset = offset;
                assert_eq!(
                    explorer.sticky_indices(height),
                    reference_sticky_indices(&explorer, height)
                );
            }
        }
        explorer.selected = 9_999;
        assert!(!explorer.collapse_current_deferred());
        assert_eq!(explorer.selected, 0);
    }

    #[test]
    fn indexed_reveal_handles_wide_trees_replacement_and_hash_collisions() {
        let mut explorer = wide_explorer(20_000);
        for index in [1, 20_000, 9_999, 20, 15_001] {
            let path = explorer.entries[index].path.clone();
            assert!(!explorer.reveal_file_deferred(&path));
            assert_eq!(explorer.selected, index);
        }
        let path = explorer.entries[15_000].path.clone();
        // A compact fingerprint is only a hint: a colliding/stale candidate
        // must never reveal the wrong file.
        explorer
            .indices
            .paths
            .insert(FileExplorer::path_key(&path), 1);
        assert_eq!(explorer.find_path(&path), Some(15_000));
        explorer.entries[15_000].path = PathBuf::from("/project/replacement.rs");
        assert_eq!(explorer.find_path(&path), None);
        assert_eq!(
            explorer.find_path(Path::new("/project/replacement.rs")),
            Some(15_000)
        );
        explorer.rebuild_parent_indices();
        assert_eq!(
            explorer.find_path(Path::new("/project/replacement.rs")),
            Some(15_000)
        );
    }

    #[test]
    fn refresh_applies_current_git_decorations_without_copying_statuses_to_worker() {
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("changed.rs");
        std::fs::write(&path, "source").unwrap();
        let mut explorer = FileExplorer::new(workspace.path().to_path_buf());
        explorer.apply_git_status_changes(Some(workspace.path()), [("changed.rs", 'M')]);
        let request = explorer.refresh_request();
        explorer.apply_git_status_changes(Some(workspace.path()), [("changed.rs", 'A')]);
        let (canonical, entries, matches) = FileExplorer::build_refresh_entries(request);
        assert!(
            entries
                .iter()
                .all(|entry| entry.git_status == GitStatus::Unmodified)
        );
        explorer.apply_refresh_entries(canonical, entries, matches);
        assert_eq!(
            explorer.entries[explorer.find_path(&path).unwrap()].git_status,
            GitStatus::Added
        );
    }

    #[test]
    #[ignore = "comparative release benchmark of large-tree tab reveal"]
    fn benchmark_explorer_path_reveal() {
        let explorer = wide_explorer(50_000);
        let paths: Vec<_> = (0..500)
            .map(|index| explorer.entries[1 + (index * 97 % 50_000)].path.clone())
            .collect();
        let mut linear = Vec::new();
        let mut indexed = Vec::new();
        for round in 0..7 {
            for reuse in [round % 2 == 0, round % 2 != 0] {
                let start = std::time::Instant::now();
                for path in &paths {
                    let result = if reuse {
                        explorer.find_path(std::hint::black_box(path))
                    } else {
                        explorer
                            .entries
                            .iter()
                            .position(|entry| entry.path == *path)
                    };
                    std::hint::black_box(result);
                }
                if reuse {
                    indexed.push(start.elapsed());
                } else {
                    linear.push(start.elapsed());
                }
            }
        }
        linear.sort();
        indexed.sort();
        eprintln!(
            "Explorer 50k entries / 500 tab reveals: linear={:?}, indexed={:?}",
            linear[3], indexed[3]
        );
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_explorer_sticky_ancestors() {
        let mut explorer = wide_explorer(50_000);
        explorer.scroll_offset = 49_980;
        let mut scanning = Vec::new();
        let mut indexed = Vec::new();
        for _ in 0..7 {
            let started = std::time::Instant::now();
            for _ in 0..500 {
                std::hint::black_box(reference_sticky_indices(
                    std::hint::black_box(&explorer),
                    20,
                ));
            }
            scanning.push(started.elapsed());
            let started = std::time::Instant::now();
            for _ in 0..500 {
                std::hint::black_box(explorer.sticky_indices(std::hint::black_box(20)));
            }
            indexed.push(started.elapsed());
        }
        scanning.sort();
        indexed.sort();
        eprintln!(
            "explorer sticky headers 50,000 siblings, 500 scrolls: scan={:?}, indexed={:?}",
            scanning[3], indexed[3]
        );
    }

    #[test]
    fn name_sort_ignores_case_and_keeps_directories_first_after_refresh() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["HiRISC", "HiRISC_s7", "HiRISC_v2", "arm_cache", "axi_rv32"] {
            std::fs::create_dir(temp.path().join(name)).unwrap();
        }
        for name in ["README.md", "alpha.txt"] {
            std::fs::write(temp.path().join(name), "").unwrap();
        }
        for name in ["Zulu.rs", "beta.rs"] {
            std::fs::write(temp.path().join("HiRISC").join(name), "").unwrap();
        }

        let mut explorer = FileExplorer::new(temp.path().to_path_buf());
        assert_eq!(
            explorer
                .entries
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            [
                "arm_cache",
                "axi_rv32",
                "HiRISC",
                "HiRISC_s7",
                "HiRISC_v2",
                "alpha.txt",
                "README.md"
            ]
        );

        explorer.selected = 2;
        explorer.toggle_or_open_deferred();
        let (root, entries, matches) =
            FileExplorer::build_refresh_entries(explorer.refresh_request());
        explorer.apply_refresh_entries(root, entries, matches);
        assert_eq!(
            explorer
                .entries
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            [
                "arm_cache",
                "axi_rv32",
                "HiRISC",
                "beta.rs",
                "Zulu.rs",
                "HiRISC_s7",
                "HiRISC_v2",
                "alpha.txt",
                "README.md"
            ]
        );
    }

    #[test]
    fn other_sort_modes_break_ties_with_case_insensitive_names() {
        let temp = tempfile::tempdir().unwrap();
        let modified = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for name in ["Zulu.rs", "alpha.rs", "Beta.rs"] {
            let file = std::fs::File::create(temp.path().join(name)).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(modified))
                .unwrap();
        }
        let mut explorer = FileExplorer::new(temp.path().to_path_buf());
        for mode in [
            ExplorerSortMode::Size,
            ExplorerSortMode::Modified,
            ExplorerSortMode::Type,
        ] {
            explorer.sort_mode = mode;
            explorer.refresh();
            assert_eq!(
                explorer
                    .entries
                    .iter()
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>(),
                ["alpha.rs", "Beta.rs", "Zulu.rs"],
                "{mode:?}"
            );
        }
    }

    #[test]
    fn sticky_scrolling_tracks_nested_folders_and_sibling_boundaries() {
        let mut explorer = make_explorer(vec![
            dir_entry("/project/src", "src", 0),
            dir_entry("/project/src/nested", "nested", 1),
            file_entry("/project/src/nested/a", "a", 2),
            file_entry("/project/src/nested/b", "b", 2),
            file_entry("/project/src/nested/c", "c", 2),
            file_entry("/project/src/other", "other", 1),
            dir_entry("/project/tests", "tests", 0),
            file_entry("/project/tests/a", "a", 1),
            file_entry("/project/tests/b", "b", 1),
            file_entry("/project/tests/c", "c", 1),
        ]);
        for entry in &mut explorer.entries {
            entry.expanded = entry.is_dir;
        }
        explorer.visible_height = 3;
        assert_eq!(explorer.viewport_indices(3), vec![0, 1, 2]);
        explorer.scroll_offset = 2;
        assert_eq!(explorer.viewport_indices(3), vec![0, 1, 4]);
        assert_eq!(explorer.entry_at_row(0, 3), Some(0));
        assert_eq!(explorer.entry_at_row(1, 3), Some(1));
        assert_eq!(explorer.entry_at_row(2, 3), Some(4));
        assert_eq!(explorer.entry_at_row(3, 3), None);

        explorer.scroll_offset = 4;
        assert_eq!(explorer.viewport_indices(3), vec![0, 5, 6]);
        explorer.scroll_offset = 6;
        assert_eq!(explorer.viewport_indices(3), vec![6, 7, 8]);
        explorer.scroll_down(100);
        assert_eq!(explorer.viewport_indices(3), vec![6, 8, 9]);

        // Moving up into a row covered by a header must reveal that file.
        explorer.selected = 9;
        for _ in 0..9 {
            explorer.move_up();
            assert!(explorer.viewport_indices(3).contains(&explorer.selected));
        }
        for _ in 0..9 {
            explorer.move_down();
            assert!(explorer.viewport_indices(3).contains(&explorer.selected));
        }
        explorer.scroll_offset = 2;
        explorer.selected = 3;
        explorer.ensure_selection_visible();
        assert!(explorer.viewport_indices(3).contains(&3));
    }

    #[test]
    fn sticky_scrolling_leaves_content_visible_in_tiny_and_deep_trees() {
        let mut path = PathBuf::from("/project");
        let mut entries = Vec::new();
        for depth in 0..8 {
            path.push("nested");
            let mut entry = dir_entry(path.to_str().unwrap(), "nested", depth);
            entry.expanded = true;
            entries.push(entry);
        }
        for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            entries.push(file_entry(path.join(name).to_str().unwrap(), name, 8));
        }
        let mut explorer = make_explorer(entries);
        explorer.scroll_offset = 8;
        assert!(explorer.viewport_indices(0).is_empty());
        assert_eq!(explorer.viewport_indices(1), vec![8]);
        assert_eq!(explorer.viewport_indices(2), vec![0, 9]);
        assert_eq!(explorer.sticky_indices(8), vec![0, 1, 2, 3, 4]);
        assert_eq!(explorer.viewport_indices(8).last(), Some(&15));
        assert!(make_explorer(vec![]).viewport_indices(5).is_empty());
    }

    #[test]
    fn centered_reveal_moves_only_files_outside_the_viewport_to_the_middle() {
        let mut explorer = wide_explorer(100);
        explorer.visible_height = 11;
        // Row 30 is covered by the sticky folder at offset 30; row 31 lies
        // just below the viewport at offset 20.
        for (selected, offset) in [(30, 30), (31, 20), (70, 0), (20, 80)] {
            explorer.scroll_offset = offset;
            let target = explorer.entries[selected].path.clone();
            assert!(!explorer.reveal_file_centered_deferred(&target));
            assert_eq!(explorer.viewport_indices(11)[5], selected);
        }
        let first = explorer.entries[1].path.clone();
        explorer.reveal_file_centered_deferred(&first);
        assert_eq!(explorer.scroll_offset, 0);
        let last = explorer.entries[100].path.clone();
        explorer.reveal_file_centered_deferred(&last);
        assert_eq!(explorer.scroll_offset, 90);
        assert_eq!(explorer.viewport_indices(11).last(), Some(&100));
    }

    #[test]
    fn centered_reveal_keeps_visible_files_at_their_current_rows() {
        let mut explorer = wide_explorer(100);
        explorer.visible_height = 11;
        for offset in [0, 20, 90] {
            explorer.scroll_offset = offset;
            let visible_files: Vec<_> = explorer
                .viewport_indices(11)
                .into_iter()
                .filter(|&index| !explorer.entries[index].is_dir)
                .collect();
            for selected in visible_files {
                let target = explorer.entries[selected].path.clone();
                // Both the preview and the subsequent permanent open leave
                // visible rows in place, including the top and bottom edges.
                for _ in 0..2 {
                    assert!(!explorer.reveal_file_centered_deferred(&target));
                    assert_eq!(explorer.selected, selected);
                    assert_eq!(explorer.scroll_offset, offset);
                    explorer.set_viewport_height(11);
                    assert_eq!(explorer.scroll_offset, offset);
                }
            }
        }
    }

    #[test]
    fn background_refresh_preserves_manual_scroll_with_an_offscreen_selection() {
        for selected in [0, 5, 45, 90] {
            let mut explorer = wide_explorer(100);
            explorer.visible_height = 9;
            explorer.selected = selected;
            explorer.scroll_down(40);
            let selected_path = explorer.entries[selected].path.clone();
            let visible: Vec<_> = explorer
                .viewport_indices(9)
                .into_iter()
                .map(|index| explorer.entries[index].path.clone())
                .collect();
            explorer.apply_refresh_entries(
                explorer.root.clone(),
                explorer.entries.clone(),
                Default::default(),
            );
            assert_eq!(
                explorer.scroll_offset, 40,
                "selection at {selected} must not move the viewport"
            );
            assert_eq!(explorer.entries[explorer.selected].path, selected_path);
            assert_eq!(
                explorer
                    .viewport_indices(9)
                    .into_iter()
                    .map(|index| explorer.entries[index].path.clone())
                    .collect::<Vec<_>>(),
                visible
            );
        }
    }

    #[test]
    fn background_refresh_anchors_visible_files_when_rows_change_above_them() {
        let mut explorer = wide_explorer(100);
        explorer.visible_height = 9;
        explorer.selected = 45;
        explorer.scroll_down(40);
        let selected_path = explorer.entries[explorer.selected].path.clone();
        let visible: Vec<_> = explorer
            .viewport_indices(9)
            .into_iter()
            .map(|index| explorer.entries[index].path.clone())
            .collect();
        for inserting in [true, false] {
            let mut entries = explorer.entries.clone();
            if inserting {
                entries.insert(1, file_entry("/project/wide/added.rs", "added.rs", 1));
            } else {
                entries.remove(1);
            }
            explorer.apply_refresh_entries(explorer.root.clone(), entries, Default::default());
            assert_eq!(explorer.scroll_offset, if inserting { 41 } else { 40 });
            assert_eq!(explorer.entries[explorer.selected].path, selected_path);
            assert_eq!(
                explorer
                    .viewport_indices(9)
                    .into_iter()
                    .map(|index| explorer.entries[index].path.clone())
                    .collect::<Vec<_>>(),
                visible
            );
        }
    }

    #[test]
    fn background_refresh_falls_back_and_clamps_when_visible_files_are_removed() {
        let mut explorer = wide_explorer(100);
        explorer.visible_height = 9;
        explorer.scroll_down(40);
        let next = explorer.entries[41].path.clone();
        let mut entries = explorer.entries.clone();
        entries.remove(40);
        explorer.apply_refresh_entries(explorer.root.clone(), entries, Default::default());
        assert_eq!(explorer.scroll_offset, 40);
        assert_eq!(explorer.entries[explorer.scroll_offset].path, next);
        let mut entries = explorer.entries.clone();
        entries.truncate(20);
        explorer.apply_refresh_entries(explorer.root.clone(), entries, Default::default());
        assert_eq!(
            explorer.scroll_offset, 11,
            "a shorter tree should stay on its last page"
        );
        explorer.apply_refresh_entries(explorer.root.clone(), Vec::new(), Default::default());
        assert_eq!(explorer.scroll_offset, 0);
        assert_eq!(explorer.selected, 0);
        assert!(explorer.viewport_indices(9).is_empty());
    }

    #[test]
    fn centered_reveal_uses_the_first_actual_viewport_and_then_allows_manual_scrolling() {
        let mut explorer = wide_explorer(100);
        explorer.visible_height = 0;
        let target = explorer.entries[50].path.clone();
        explorer.reveal_file_centered_deferred(&target);
        explorer.set_viewport_height(0);
        explorer.set_viewport_height(9);
        assert_eq!(explorer.viewport_indices(9)[4], 50);
        explorer.scroll_down(3);
        let manual = explorer.scroll_offset;
        explorer.set_viewport_height(9);
        assert_eq!(explorer.scroll_offset, manual);
        explorer.apply_refresh_entries(
            explorer.root.clone(),
            explorer.entries.clone(),
            Default::default(),
        );
        assert_eq!(explorer.scroll_offset, manual);
    }

    #[test]
    fn centered_reveal_waits_for_async_folder_expansion_and_final_layout() {
        let temp = tempfile::tempdir().unwrap();
        let nested = temp.path().join("one/two");
        std::fs::create_dir_all(&nested).unwrap();
        for index in 0..100 {
            std::fs::write(nested.join(format!("file-{index:03}.rs")), "source").unwrap();
        }
        let target = nested.join("file-050.rs");
        let mut explorer = FileExplorer::new_deferred(temp.path().to_path_buf());
        assert!(explorer.reveal_file_centered_deferred(&target));
        explorer.set_viewport_height(11);
        let request = explorer.refresh_request();
        let (root, entries, matches) = FileExplorer::build_refresh_entries(request);
        explorer.apply_refresh_entries(root, entries, matches);
        assert_eq!(
            explorer.entries[explorer.viewport_indices(11)[5]].path,
            target
        );
        explorer.set_viewport_height(9);
        assert_eq!(
            explorer.entries[explorer.viewport_indices(9)[4]].path,
            target
        );
    }

    #[test]
    fn deferred_reveal_selects_after_worker_tree_rebuild() {
        let temp = tempfile::tempdir().expect("temporary workspace");
        let nested = temp.path().join("one").join("two");
        std::fs::create_dir_all(&nested).expect("nested directory");
        let target = nested.join("target.rs");
        std::fs::write(&target, "fn main() {}\n").expect("target file");

        let mut explorer = FileExplorer::new_deferred(temp.path().to_path_buf());
        explorer.visible_height = 2;
        assert!(explorer.reveal_file_deferred(&target));
        assert!(
            explorer.entries.is_empty(),
            "UI path must not scan directories"
        );

        let request = explorer.refresh_request();
        let (canonical_root, entries, matches) = FileExplorer::build_refresh_entries(request);
        explorer.apply_refresh_entries(canonical_root, entries, matches);

        assert_eq!(explorer.entries[explorer.selected].path, target);
        assert!(explorer.selected >= explorer.scroll_offset);
        assert!(explorer.selected < explorer.scroll_offset + explorer.visible_height);
    }

    fn noncanonical_test_root(label: &str) -> (PathBuf, PathBuf) {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::current_dir()
            .expect("current directory")
            .join("target")
            .join("test-paths")
            .join(format!("vtcode-explorer-{label}-{unique}"));
        std::fs::create_dir_all(root.join("nested")).expect("test directory");
        let file = root.join("tracked.txt");
        std::fs::write(&file, "contents\n").expect("test file");
        (root, file)
    }

    #[test]
    fn git_status_matches_files_from_noncanonical_workspace_root() {
        let (root, file) = noncanonical_test_root("relative-root");
        let noncanonical_root = root.join("nested").join("..");
        let mut explorer = FileExplorer {
            find: Default::default(),
            root: noncanonical_root.clone(),
            canonical_root: std::fs::canonicalize(&noncanonical_root).expect("canonical root"),
            entries: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            horizontal: Default::default(),
            visible_height: 5,
            git_statuses: Default::default(),
            git_untracked_directories: Default::default(),
            sort_mode: ExplorerSortMode::Name,
            ordering: crate::file_order::FileOrder::system(),
            expanded_dirs: FxHashSet::default(),
            pending_reveal: None,
            center_reveal_pending: false,
            indices: ExplorerIndices::default(),
            directory_cache: DirectoryCache::default(),
            ignore_cache: IgnoreCache::default(),
            exclude_rules: default_exclusions(),
            exclude_patterns: std::sync::Arc::new(crate::settings::default_files_exclude()),
        };
        Arc::make_mut(&mut explorer.git_statuses).insert(
            std::fs::canonicalize(&file).expect("canonical file"),
            GitStatus::Modified.into(),
        );
        explorer.scan_dir(&noncanonical_root, 0, None, None);
        let tracked = explorer
            .entries
            .iter()
            .find(|entry| {
                entry
                    .path
                    .file_name()
                    .is_some_and(|name| name == "tracked.txt")
            })
            .expect("tracked file in explorer");
        assert_eq!(tracked.git_status, GitStatus::Modified);

        drop(explorer);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn deferred_explorer_construction_does_not_scan_the_filesystem() {
        let root = PathBuf::from("/workspace");
        let explorer = FileExplorer::new_deferred(root.clone());

        assert_eq!(explorer.root, root);
        assert!(explorer.entries.is_empty());
    }

    #[test]
    fn deferred_directory_toggle_only_mutates_expansion_state() {
        let mut explorer = make_explorer(vec![
            dir_entry("/project/src", "src", 0),
            file_entry("/project/README.md", "README.md", 0),
        ]);
        let original_len = explorer.entries.len();

        let (path, tree_changed) = explorer.toggle_or_open_deferred();

        assert_eq!(path, None);
        assert!(tree_changed);
        assert_eq!(explorer.entries.len(), original_len);
        assert!(explorer.expanded_dirs.contains(Path::new("/project/src")));
    }

    #[test]
    fn background_git_status_updates_visible_file_decorations() {
        let mut explorer = make_explorer(vec![file_entry("/project/src/main.rs", "main.rs", 1)]);

        explorer.apply_git_status_changes(None, [("src/main.rs", 'M')]);

        assert_eq!(explorer.entries[0].git_status, GitStatus::Modified);
    }

    #[test]
    fn background_git_status_decorates_changed_file_ancestors() {
        let mut explorer = make_explorer(vec![
            dir_entry("/project/src", "src", 0),
            dir_entry("/project/src/editor", "editor", 1),
            file_entry("/project/src/editor/main.rs", "main.rs", 2),
        ]);

        explorer.apply_git_status_changes(None, [("src/editor/main.rs", 'M')]);

        assert!(
            explorer
                .entries
                .iter()
                .all(|entry| entry.git_status == GitStatus::Modified)
        );
    }

    #[test]
    fn directory_decoration_preserves_all_descendant_statuses() {
        let mut explorer = make_explorer(vec![
            dir_entry("/project/src", "src", 0),
            file_entry("/project/src/changed.rs", "changed.rs", 1),
            file_entry("/project/src/new.rs", "new.rs", 1),
        ]);

        explorer.apply_git_status_changes(None, [("src/changed.rs", 'M'), ("src/new.rs", 'A')]);

        assert_eq!(explorer.entries[0].git_status, GitStatus::Added);
        assert_eq!(
            explorer.entries[0]
                .git_status_summary
                .statuses()
                .collect::<Vec<_>>(),
            vec![GitStatus::Modified, GitStatus::Added]
        );
        assert_eq!(explorer.entries[1].git_status, GitStatus::Modified);
        assert_eq!(explorer.entries[2].git_status, GitStatus::Added);
    }

    #[test]
    fn directory_decoration_clears_with_git_status() {
        let mut explorer = make_explorer(vec![dir_entry("/project/src", "src", 0)]);
        explorer.apply_git_status_changes(None, [("src/main.rs", 'M')]);
        assert_eq!(explorer.entries[0].git_status, GitStatus::Modified);

        explorer.apply_git_status_changes(None, std::iter::empty());

        assert_eq!(explorer.entries[0].git_status, GitStatus::Unmodified);
        assert_eq!(
            explorer.entries[0].git_status_summary,
            GitStatusSummary::default()
        );
    }

    #[test]
    fn collapsed_filesystem_directory_keeps_descendant_statuses() {
        let (root, _) = noncanonical_test_root("collapsed-status");
        std::fs::create_dir_all(root.join("src").join("nested")).expect("nested directory");
        // This fixture lives under the checkout's ignored test-output folder.
        // Give it its own repository so those parent rules do not apply.
        let repo = git2::Repository::init(&root).expect("isolated fixture repository");
        repo.config()
            .unwrap()
            .set_str("core.excludesFile", "")
            .unwrap();
        let canonical_root = std::fs::canonicalize(&root).expect("canonical root");
        let mut explorer = FileExplorer::new(root.clone());

        explorer.apply_git_status_changes(
            Some(&canonical_root),
            [("src/nested/changed.rs", 'M'), ("src/nested/new.rs", 'A')],
        );

        let src = explorer
            .entries
            .iter()
            .find(|entry| entry.name == "src")
            .expect("collapsed src directory");
        assert!(!src.expanded);
        assert_eq!(
            src.git_status_summary.statuses().collect::<Vec<_>>(),
            vec![GitStatus::Modified, GitStatus::Added]
        );
        assert_eq!(
            explorer
                .root_git_status_summary()
                .statuses()
                .collect::<Vec<_>>(),
            vec![GitStatus::Modified, GitStatus::Added]
        );

        drop(explorer);
        drop(repo);
        let _ = std::fs::remove_dir_all(root);
    }

    // ── calc_drop_dest_dir ──

    #[test]
    fn test_dest_dir_on_directory() {
        let entry = dir_entry("/project/src", "src", 0);
        let dest = FileExplorer::calc_drop_dest_dir(&entry);
        assert_eq!(dest, PathBuf::from("/project/src"));
    }

    #[test]
    fn test_dest_dir_on_file() {
        let entry = file_entry("/project/src/main.rs", "main.rs", 1);
        let dest = FileExplorer::calc_drop_dest_dir(&entry);
        assert_eq!(dest, PathBuf::from("/project/src"));
    }

    #[test]
    fn test_dest_dir_on_root_file() {
        let entry = file_entry("/Cargo.toml", "Cargo.toml", 0);
        let dest = FileExplorer::calc_drop_dest_dir(&entry);
        assert_eq!(dest, PathBuf::from("/"));
    }

    // ── is_valid_move ──

    #[test]
    fn test_reject_same_directory_move() {
        let drag = Path::new("/project/src/main.rs");
        let dest = Path::new("/project/src");
        assert!(!FileExplorer::is_valid_move(drag, dest));
    }

    #[test]
    fn test_reject_move_into_self() {
        let drag = Path::new("/project/src");
        let dest = Path::new("/project/src/sub");
        assert!(!FileExplorer::is_valid_move(drag, dest));
    }

    #[test]
    fn test_accept_cross_directory_move() {
        let drag = Path::new("/project/src/main.rs");
        let dest = Path::new("/project/tests");
        assert!(FileExplorer::is_valid_move(drag, dest));
    }

    #[test]
    fn test_accept_move_to_parent() {
        let drag = Path::new("/project/src/sub/file.rs");
        let dest = Path::new("/project/src");
        assert!(FileExplorer::is_valid_move(drag, dest));
    }

    #[test]
    fn test_reject_move_dir_into_own_child() {
        let drag = Path::new("/project/src");
        let dest = Path::new("/project/src/nested/deep");
        assert!(!FileExplorer::is_valid_move(drag, dest));
    }

    // ── move_up / move_down ──

    #[test]
    fn test_move_up_from_top_stays() {
        let mut exp = make_explorer(vec![file_entry("/a", "a", 0), file_entry("/b", "b", 0)]);
        exp.selected = 0;
        exp.move_up();
        assert_eq!(exp.selected, 0);
    }

    #[test]
    fn test_move_up_decrements() {
        let mut exp = make_explorer(vec![
            file_entry("/a", "a", 0),
            file_entry("/b", "b", 0),
            file_entry("/c", "c", 0),
        ]);
        exp.selected = 2;
        exp.move_up();
        assert_eq!(exp.selected, 1);
    }

    #[test]
    fn test_move_down_from_bottom_stays() {
        let mut exp = make_explorer(vec![file_entry("/a", "a", 0), file_entry("/b", "b", 0)]);
        exp.selected = 1;
        exp.move_down();
        assert_eq!(exp.selected, 1);
    }

    #[test]
    fn test_move_down_increments() {
        let mut exp = make_explorer(vec![file_entry("/a", "a", 0), file_entry("/b", "b", 0)]);
        exp.selected = 0;
        exp.move_down();
        assert_eq!(exp.selected, 1);
    }

    #[test]
    fn test_move_down_scrolls_when_past_visible() {
        let mut exp = make_explorer(vec![
            file_entry("/a", "a", 0),
            file_entry("/b", "b", 0),
            file_entry("/c", "c", 0),
            file_entry("/d", "d", 0),
            file_entry("/e", "e", 0),
            file_entry("/f", "f", 0),
        ]);
        exp.visible_height = 3;
        exp.selected = 2;
        exp.move_down();
        assert_eq!(exp.selected, 3);
        assert_eq!(exp.scroll_offset, 1);
    }

    #[test]
    fn test_move_up_scrolls_when_before_offset() {
        let mut exp = make_explorer(vec![
            file_entry("/a", "a", 0),
            file_entry("/b", "b", 0),
            file_entry("/c", "c", 0),
        ]);
        exp.selected = 1;
        exp.scroll_offset = 1;
        exp.move_up();
        assert_eq!(exp.selected, 0);
        assert_eq!(exp.scroll_offset, 0);
    }

    // ── scroll_up / scroll_down ──

    #[test]
    fn test_scroll_up_saturates_at_zero() {
        let mut exp = make_explorer(vec![file_entry("/a", "a", 0)]);
        exp.scroll_offset = 0;
        exp.scroll_up(5);
        assert_eq!(exp.scroll_offset, 0);
    }

    #[test]
    fn test_scroll_down_clamps_to_max() {
        let mut exp = make_explorer(vec![
            file_entry("/a", "a", 0),
            file_entry("/b", "b", 0),
            file_entry("/c", "c", 0),
        ]);
        exp.visible_height = 2;
        exp.scroll_down(100);
        // max = 3 - max(2,1) = 1
        assert_eq!(exp.scroll_offset, 1);
    }

    // ── empty explorer ──

    #[test]
    fn test_move_on_empty_entries() {
        let mut exp = make_explorer(vec![]);
        exp.move_up();
        exp.move_down();
        assert_eq!(exp.selected, 0);
    }

    // ── collapse_current ──

    #[test]
    fn test_collapse_navigates_to_parent() {
        let mut exp = make_explorer(vec![
            dir_entry("/project/src", "src", 0),
            file_entry("/project/src/main.rs", "main.rs", 1),
            file_entry("/project/src/lib.rs", "lib.rs", 1),
        ]);
        exp.entries[0].expanded = true;
        exp.selected = 2; // lib.rs
        exp.collapse_current();
        // Should navigate to parent dir "src" at index 0
        assert_eq!(exp.selected, 0);
    }

    // ── sort mode label ──

    #[test]
    fn test_sort_mode_labels() {
        assert_eq!(ExplorerSortMode::Name.label(), "Name");
        assert_eq!(ExplorerSortMode::Size.label(), "Size");
        assert_eq!(ExplorerSortMode::Modified.label(), "Date Modified");
        assert_eq!(ExplorerSortMode::Type.label(), "Type");
    }

    #[test]
    fn test_toggle_or_open_file_returns_path() {
        let mut exp = make_explorer(vec![
            dir_entry("/project/src", "src", 0),
            file_entry("/project/src/main.rs", "main.rs", 1),
        ]);
        exp.selected = 1; // file entry
        let result = exp.toggle_or_open();
        assert_eq!(result, Some(PathBuf::from("/project/src/main.rs")));
    }

    #[test]
    fn test_toggle_or_open_empty() {
        let mut exp = make_explorer(vec![]);
        let result = exp.toggle_or_open();
        assert_eq!(result, None);
    }

    #[test]
    fn test_collapse_all_clears_expanded() {
        let mut exp = make_explorer(vec![
            dir_entry("/project/src", "src", 0),
            file_entry("/project/src/main.rs", "main.rs", 1),
        ]);
        exp.entries[0].expanded = true;
        exp.expanded_dirs.insert(PathBuf::from("/project/src"));
        exp.selected = 1;
        exp.collapse_all();
        assert!(exp.expanded_dirs.is_empty());
        assert_eq!(exp.scroll_offset, 0);
    }

    #[test]
    fn test_collapse_current_on_empty() {
        let mut exp = make_explorer(vec![]);
        exp.collapse_current(); // should not panic
    }

    #[test]
    fn test_collapse_all_on_empty() {
        let mut exp = make_explorer(vec![]);
        exp.collapse_all(); // should not panic
    }

    #[test]
    fn test_is_valid_move_prevents_circular() {
        // Moving a parent into its own child should be rejected
        let drag = Path::new("/a/b/c");
        let dest = Path::new("/a/b/c/d");
        assert!(!FileExplorer::is_valid_move(drag, dest));
    }

    #[test]
    fn test_is_valid_move_allows_sibling() {
        // Moving between sibling directories should be allowed
        let drag = Path::new("/a/x/file.txt");
        let dest = Path::new("/a/b");
        assert!(FileExplorer::is_valid_move(drag, dest));
    }
}
