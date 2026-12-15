//! Snapshot-based Git blame. Git and buffer comparisons stay off the UI thread.
use crate::app::{App, Tab, TabKind};
use crate::background::{BackgroundResult, BlameCacheKey};
use ropey::Rope;
use rustc_hash::FxHashMap;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[path = "blame_open.rs"]
mod open;
pub(crate) use open::{
    Opening, draw as draw_opening, finish_history, finish_line, finish_snapshot, interrupt,
    open_commit_file, open_line_file, open_parent_file, open_previous, open_revision, retry,
    tab_title,
};

#[derive(Debug)]
pub(crate) struct Commit {
    pub hash: String,
    pub parent_hash: Option<String>,
    pub author: String,
    pub email: String,
    pub age: String,
    pub date: String,
    pub committed_at: String,
    pub summary: String,
    pub path: PathBuf,
    pub message: String,
}

#[derive(Clone, Debug)]
pub(crate) enum Line {
    Committed(Arc<Commit>),
    Uncommitted,
    Empty,
}

impl Line {
    pub fn label(&self) -> String {
        match self {
            Self::Committed(commit) => format!("{}, {}", commit.author, commit.age),
            Self::Uncommitted => "Uncommitted changes".into(),
            Self::Empty => String::new(),
        }
    }
}

pub(crate) struct Document {
    pub path: PathBuf,
    pub revision: Option<Arc<Revision>>,
    pub rope: Rope,
    pub key: Option<BlameCacheKey>,
    pub lines: Vec<Line>,
    pub commit_lines: Vec<Option<usize>>,
    pub notice: Option<String>,
}

/// The repository and tree path are pinned, even after a rename or HEAD change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    pub workdir: PathBuf,
    pub path: PathBuf,
    pub working_file: PathBuf,
    pub hash: String,
    pub date: String,
    pub summary: String,
    /// A separate highlighting cache identity; this path is never read or written.
    pub syntax_path: PathBuf,
}

impl Revision {
    pub(crate) fn matches_commit_file(&self, commit: &Commit) -> bool {
        self.hash == commit.hash && self.path == commit.path
    }

    pub fn file_path(&self) -> PathBuf {
        self.workdir.join(&self.path)
    }

    pub fn short_hash(&self) -> &str {
        self.hash.get(..7).unwrap_or(&self.hash)
    }

    pub fn tab_title(&self) -> String {
        let path = self.file_path();
        let name = crate::remote::workspace::display_name(&path)
            .map(std::borrow::Cow::Owned)
            .unwrap_or_else(|| self.path.file_name().unwrap_or_default().to_string_lossy());
        format!("{} @ {}", name, self.short_hash())
    }
}

fn clean(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(limit)
        .collect()
}

fn commit_date(time: git2::Time) -> String {
    format_commit_time(time, "%Y-%m-%d")
}

fn format_commit_time(time: git2::Time, format: &str) -> String {
    let offset = chrono::FixedOffset::east_opt(time.offset_minutes().saturating_mul(60));
    chrono::DateTime::from_timestamp(time.seconds(), 0)
        .and_then(|date| offset.map(|offset| date.with_timezone(&offset)))
        .map_or_else(
            || "Unknown date".into(),
            |date| date.format(format).to_string(),
        )
}

#[cfg(test)]
pub(crate) fn prepare(path: PathBuf, rope: Rope, previous: Option<Arc<Document>>) -> Document {
    prepare_at(path, rope, previous, None)
}

fn prepare_at(
    path: PathBuf,
    rope: Rope,
    previous: Option<Arc<Document>>,
    revision: Option<Arc<Revision>>,
) -> Document {
    prepare_cancellable(path, rope, previous, revision, None)
}

pub(crate) fn prepare_cancellable(
    path: PathBuf,
    rope: Rope,
    previous: Option<Arc<Document>>,
    revision: Option<Arc<Revision>>,
    cancel: Option<&crate::background::CancellationToken>,
) -> Document {
    let check_cancelled = || {
        if cancel.is_some_and(|cancel| cancel.is_cancelled()) {
            Err("Git blame cancelled".to_owned())
        } else {
            Ok(())
        }
    };
    let result = (|| -> Result<Document, String> {
        check_cancelled()?;
        let repository = git2::Repository::discover(revision.as_ref().map_or_else(
            || path.parent().unwrap_or(&path),
            |revision| revision.workdir.as_path(),
        ))
        .map_err(|_| "Git blame is available for files in a Git repository.".to_string())?;
        check_cancelled()?;
        let workdir = repository
            .workdir()
            .ok_or("This repository has no working directory.")?;
        let relative = revision
            .as_ref()
            .map(|revision| revision.path.clone())
            .or_else(|| crate::app_git::repository_relative_path(workdir, &path))
            .ok_or("This file is outside the repository.")?;
        let head = match revision.as_ref() {
            Some(revision) => {
                git2::Oid::from_str(&revision.hash).and_then(|id| repository.find_commit(id))
            }
            None => repository.head().and_then(|head| head.peel_to_commit()),
        }
        .map_err(|_| "This repository has no committed history yet.")?;
        let tree = head.tree().map_err(|e| e.to_string())?;
        let entry = tree
            .get_path(&relative)
            .map_err(|_| "This file has no committed history yet.")?;
        let blob = repository
            .find_blob(entry.id())
            .map_err(|e| e.to_string())?;
        let metadata = if revision.is_none() {
            std::fs::metadata(&path).ok()
        } else {
            None
        };
        let key = BlameCacheKey {
            file_path: path.clone(),
            head_id: head.id().to_string(),
            disk_modified: metadata.as_ref().and_then(|meta| meta.modified().ok()),
            disk_len: metadata.as_ref().map_or(0, std::fs::Metadata::len),
            line_count: rope.len_lines(),
        };
        if let Some(previous) = previous.as_ref().filter(|previous| {
            previous.key.as_ref() == Some(&key) && previous.rope.is_instance(&rope)
        }) {
            return Ok(Document {
                path: path.clone(),
                revision: revision.clone(),
                rope: rope.clone(),
                key: Some(key),
                lines: previous.lines.clone(),
                commit_lines: previous.commit_lines.clone(),
                notice: previous.notice.clone(),
            });
        }
        let base = head_blame(
            &repository,
            &relative,
            head.id(),
            entry.id(),
            &check_cancelled,
        )?;
        check_cancelled()?;
        let text = rope.to_string();
        // Map unchanged buffer lines to the pinned HEAD's exact line numbers.
        // libgit2's buffer blame can incorrectly shift authors when an insertion
        // and deletion cross commit boundaries. A bounded diff avoids that
        // mutation and also handles a completely empty editor safely.
        let original = std::str::from_utf8(blob.content())
            .map_err(|_| "Git blame is unavailable for this file's stored encoding.")?
            .trim_start_matches('\u{feff}')
            .replace("\r\n", "\n");
        let buffer = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let old_lines: Vec<_> = original.split_inclusive('\n').collect();
        let new_lines: Vec<_> = buffer.split_inclusive('\n').collect();
        let diff = similar::TextDiff::configure()
            .timeout(std::time::Duration::from_millis(250))
            .diff_slices(&old_lines, &new_lines);
        let mut source_lines = vec![None; new_lines.len()];
        for op in diff
            .ops()
            .iter()
            .filter(|op| op.tag() == similar::DiffTag::Equal)
        {
            for (old, new) in op.old_range().zip(op.new_range()) {
                source_lines[new] = Some(old);
            }
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs() as i64);
        // The HEAD blame is shared between edits; only relative ages move.
        let commits: Vec<Arc<Commit>> = base
            .commits
            .iter()
            .map(|(commit, timestamp)| commit.with_age(App::format_time_ago(now, *timestamp)))
            .collect();
        let mut lines = Vec::with_capacity(rope.len_lines());
        let mut commit_lines = Vec::with_capacity(rope.len_lines());
        let mut git_line = 0;
        for line in 0..rope.len_lines() {
            check_cancelled()?;
            let source = rope.line(line);
            let original_line = source_lines.get(git_line).copied().flatten();
            // Map editor lines back to Git's LF-separated lines.
            // All editor rows within one Git line share its attribution.
            git_line += source
                .chunks()
                .map(|chunk| chunk.bytes().filter(|byte| *byte == b'\n').count())
                .sum::<usize>();
            if source.len_chars() == 0 {
                lines.push(Line::Empty);
                commit_lines.push(None);
                continue;
            }
            let Some((commit, original)) = original_line
                .and_then(|line| base.lines.get(line).copied())
                .flatten()
            else {
                lines.push(Line::Uncommitted);
                commit_lines.push(None);
                continue;
            };
            lines.push(Line::Committed(Arc::clone(&commits[commit as usize])));
            commit_lines.push(Some(original));
        }
        Ok(Document {
            path: path.clone(),
            revision: revision.clone(),
            rope: rope.clone(),
            key: Some(key),
            lines,
            commit_lines,
            notice: None,
        })
    })();
    result.unwrap_or_else(|notice| Document {
        path,
        revision,
        rope,
        key: None,
        lines: Vec::new(),
        commit_lines: Vec::new(),
        notice: Some(notice),
    })
}

/// libgit2's blame of one file at one commit. It depends only on the commit
/// and path, so edits reuse it and only redo the cheap buffer-to-HEAD mapping.
/// Before this cache, every edit pause re-walked the history with rename
/// detection (hundreds of millions of cycles for a long-lived file).
struct HeadBlame {
    /// Each commit with its timestamp, so relative ages can be refreshed.
    commits: Vec<(Arc<Commit>, i64)>,
    /// Per HEAD line (0-based): commit index and the line in that commit.
    lines: Vec<Option<(u32, usize)>>,
}

type HeadBlameKey = (PathBuf, PathBuf, git2::Oid, git2::Oid);

const HEAD_BLAME_CACHE_ENTRIES: usize = 8;

#[cfg(test)]
thread_local! {
    /// libgit2 history walks run by this thread.
    pub(crate) static HISTORY_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

static HEAD_BLAMES: std::sync::Mutex<Vec<(HeadBlameKey, Arc<HeadBlame>)>> =
    std::sync::Mutex::new(Vec::new());

fn head_blame(
    repository: &git2::Repository,
    relative: &std::path::Path,
    head: git2::Oid,
    blob: git2::Oid,
    check_cancelled: &dyn Fn() -> Result<(), String>,
) -> Result<Arc<HeadBlame>, String> {
    let key: HeadBlameKey = (
        repository.path().to_path_buf(),
        relative.to_path_buf(),
        head,
        blob,
    );
    {
        let mut cache = HEAD_BLAMES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = cache.iter().position(|(cached, _)| *cached == key) {
            let entry = cache.remove(index);
            let blame = Arc::clone(&entry.1);
            cache.push(entry);
            return Ok(blame);
        }
    }
    let mut options = git2::BlameOptions::new();
    options.newest_commit(head);
    check_cancelled()?;
    #[cfg(test)]
    HISTORY_WALKS.set(HISTORY_WALKS.get() + 1);
    let blame = repository
        .blame_file(relative, Some(&mut options))
        .map_err(|e| format!("Could not load Git blame: {e}"))?;
    check_cancelled()?;
    let mut indices = FxHashMap::default();
    let mut commits = Vec::new();
    let mut lines = Vec::new();
    for hunk in blame.iter() {
        let id = hunk.final_commit_id();
        let start = hunk.final_start_line().saturating_sub(1);
        if lines.len() < start {
            lines.resize(start, None);
        }
        if id.is_zero() {
            lines.resize(start + hunk.lines_in_hunk(), None);
            continue;
        }
        let index = *indices.entry(id).or_insert_with(|| {
            let signature = hunk.final_signature();
            let info = repository.find_commit(id).ok();
            let time = info
                .as_ref()
                .map_or_else(|| signature.when(), |commit| commit.time());
            let summary = info
                .as_ref()
                .and_then(|commit| commit.summary())
                .map_or_else(|| "Untitled commit".into(), |text| clean(text, 256));
            let message = info
                .as_ref()
                .and_then(|commit| commit.message())
                .map_or_else(String::new, |text| clean(text, usize::MAX));
            commits.push((
                Arc::new(Commit {
                    hash: id.to_string(),
                    parent_hash: info
                        .as_ref()
                        .and_then(|commit| commit.parent_ids().next())
                        .map(|id| id.to_string()),
                    author: clean(signature.name().unwrap_or("Unknown"), 256),
                    email: clean(signature.email().unwrap_or(""), 256),
                    age: String::new(),
                    date: commit_date(time),
                    committed_at: format_commit_time(time, "%Y-%m-%d %H:%M:%S %:z"),
                    summary,
                    path: hunk.path().unwrap_or(relative).to_path_buf(),
                    message,
                }),
                time.seconds(),
            ));
            (commits.len() - 1) as u32
        });
        let original = hunk.orig_start_line().saturating_sub(1);
        lines.resize(start, None);
        lines.extend((0..hunk.lines_in_hunk()).map(|offset| Some((index, original + offset))));
    }
    let blame = Arc::new(HeadBlame { commits, lines });
    let mut cache = HEAD_BLAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= HEAD_BLAME_CACHE_ENTRIES {
        cache.remove(0);
    }
    cache.push((key, Arc::clone(&blame)));
    Ok(blame)
}

impl Commit {
    /// Shares the commit when its relative age has not changed.
    fn with_age(self: &Arc<Self>, age: String) -> Arc<Self> {
        if self.age == age {
            return Arc::clone(self);
        }
        Arc::new(Self {
            hash: self.hash.clone(),
            parent_hash: self.parent_hash.clone(),
            author: self.author.clone(),
            email: self.email.clone(),
            age,
            date: self.date.clone(),
            committed_at: self.committed_at.clone(),
            summary: self.summary.clone(),
            path: self.path.clone(),
            message: self.message.clone(),
        })
    }
}

pub(crate) fn prepare_head(
    path: PathBuf,
    revision: Option<Arc<Revision>>,
    limit: u64,
) -> Result<Document, String> {
    let repo = git2::Repository::discover(revision.as_ref().map_or_else(
        || path.parent().unwrap_or(&path),
        |revision| revision.workdir.as_path(),
    ))
    .map_err(|error| error.to_string())?;
    let head = if let Some(revision) = &revision {
        repo.find_commit(git2::Oid::from_str(&revision.hash).map_err(|error| error.to_string())?)
    } else {
        repo.head().and_then(|head| head.peel_to_commit())
    }
    .map_err(|error| error.to_string())?;
    let relative = revision
        .as_ref()
        .map(|revision| revision.path.clone())
        .or_else(|| crate::app_git::repository_relative_path(repo.workdir()?, &path))
        .ok_or("File is outside the repository")?;
    let text = tree_text(
        &repo,
        &head.tree().map_err(|error| error.to_string())?,
        &relative,
        limit,
    )?
    .ok_or("This file has no committed history yet")?;
    Ok(prepare_at(path, Rope::from_str(&text), None, revision))
}

pub(crate) fn cached<'a>(
    app: &'a App,
    editor: &crate::editor::Editor,
) -> Option<&'a Arc<Document>> {
    if !app.source_control_enabled {
        return None;
    }
    let document = app.blame_documents.get(&editor.navigation_id)?;
    (!editor.bg_loading
        && document.path.as_path() == editor.file_path.as_deref()?
        && document.revision == editor.blame.revision
        && document.rope.is_instance(&editor.rope))
    .then_some(document)
}

pub(crate) struct History {
    pub file_path: PathBuf,
    pub hash: String,
    pub summary: String,
    pub before_label: String,
    pub after_label: String,
    pub contents: Rope,
    pub line: usize,
    pub diff: crate::background::PreparedDiffRefresh,
    pub revision: Arc<Revision>,
    pub previous_revision: Option<Arc<Revision>>,
}

pub(crate) struct Snapshot {
    pub revision: Arc<Revision>,
    pub previous_revision: Option<Arc<Revision>>,
    pub previous_notice: Option<String>,
    pub document: Arc<Document>,
    pub line: usize,
}

fn tree_text(
    repo: &git2::Repository,
    tree: &git2::Tree<'_>,
    path: &std::path::Path,
    limit: u64,
) -> Result<Option<String>, String> {
    let entry = match tree.get_path(path) {
        Ok(entry) => entry,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let blob = repo
        .find_blob(entry.id())
        .map_err(|error| error.to_string())?;
    if blob.size() as u64 > limit {
        return Err("This revision exceeds the configured large-file limit.".into());
    }
    if blob.is_binary() {
        return Err(crate::app_ui_state::BINARY_DIFF_MESSAGE.into());
    }
    let text = std::str::from_utf8(blob.content())
        .map_err(|_| "This revision uses an unsupported text encoding.")?;
    Ok(Some(
        text.trim_start_matches('\u{feff}').replace("\r\n", "\n"),
    ))
}

#[cfg(test)]
pub(crate) fn prepare_history(
    file_path: PathBuf,
    info: &Commit,
    line: usize,
    limit: u64,
) -> Result<History, String> {
    prepare_history_at(file_path, info, line, limit, None, Default::default())
}

pub(crate) fn revision_for(
    repo: &git2::Repository,
    commit: &git2::Commit<'_>,
    path: PathBuf,
    working_file: PathBuf,
) -> Result<Arc<Revision>, String> {
    let syntax_path = repo
        .path()
        .join("vtcode-history")
        .join(commit.id().to_string())
        .join(&path);
    Ok(Arc::new(Revision {
        workdir: repo
            .workdir()
            .ok_or("This repository has no working directory.")?
            .to_path_buf(),
        path,
        working_file,
        hash: commit.id().to_string(),
        date: commit_date(commit.time()),
        summary: clean(commit.summary().unwrap_or("Untitled commit"), 256),
        syntax_path,
    }))
}

/// Only a missing parent path needs a tree diff to look for a rename.
fn renamed_from(
    repo: &git2::Repository,
    parent: &git2::Tree<'_>,
    tree: &git2::Tree<'_>,
    path: &std::path::Path,
) -> Result<Option<PathBuf>, String> {
    let changes = repo
        .diff_tree_to_tree(Some(parent), Some(tree), None)
        .map_err(|e| e.to_string())?;
    crate::git_history::rename_source(changes, path).map_err(|e| e.to_string())
}

/// Skip unrelated commits and merges that retain a parent's file version,
/// without reading file contents. Renames and mode changes count as changes.
fn previous_file_revision(
    repo: &git2::Repository,
    revision: &Revision,
    cancel: Option<&crate::background::CancellationToken>,
) -> Result<Option<Arc<Revision>>, String> {
    let mut commit = repo
        .find_commit(git2::Oid::from_str(&revision.hash).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let mut tree = commit.tree().map_err(|e| e.to_string())?;
    let mut path = revision.path.clone();
    let entry = tree.get_path(&path).map_err(|e| e.to_string())?;
    let mut state = (entry.id(), entry.filemode_raw());
    drop(entry);
    let mut earlier = false;
    loop {
        if cancel.is_some_and(|cancel| cancel.is_cancelled()) {
            return Err("Git blame cancelled".into());
        }
        if commit.parent_count() == 0 {
            return if earlier {
                revision_for(repo, &commit, path, revision.working_file.clone()).map(Some)
            } else {
                Ok(None)
            };
        }
        let mut matching_parent = None;
        let mut file_parent = None;
        let mut parent_has_file = false;
        for index in 0..commit.parent_count() {
            let parent = commit.parent(index).map_err(
                |_| "The previous file change is unavailable in this repository; its history may be shallow.",
            )?;
            if parent.tree_id() == tree.id() {
                matching_parent = Some((parent, None));
                break;
            }
            let parent_tree = parent.tree().map_err(|e| e.to_string())?;
            let parent_state = match parent_tree.get_path(&path) {
                Ok(entry) => Some((entry.id(), entry.filemode_raw())),
                Err(error) if error.code() == git2::ErrorCode::NotFound => None,
                Err(error) => return Err(error.to_string()),
            };
            if parent_state == Some(state) {
                matching_parent = Some((parent, Some(parent_tree)));
                break;
            }
            // A merge may introduce a branch's file to a first parent that
            // never had it. Preserve that file's available branch history.
            if index == 0 || (!parent_has_file && parent_state.is_some()) {
                parent_has_file = parent_state.is_some();
                file_parent = Some((parent, parent_tree, parent_state));
            }
        }
        if let Some((parent, parent_tree)) = matching_parent {
            commit = parent;
            if let Some(parent_tree) = parent_tree {
                tree = parent_tree;
            }
            earlier = true;
            continue;
        }
        // This commit changed the file relative to every parent. Return it
        // unless it is the starting revision whose predecessor was requested.
        if earlier {
            return revision_for(repo, &commit, path, revision.working_file.clone()).map(Some);
        }
        let (parent, parent_tree, parent_state) =
            file_parent.ok_or("The previous file revision is unavailable.")?;
        if let Some(parent_state) = parent_state {
            state = parent_state;
        } else {
            let Some(old) = renamed_from(repo, &parent_tree, &tree, &path)? else {
                return Ok(None);
            };
            let entry = parent_tree.get_path(&old).map_err(|e| e.to_string())?;
            state = (entry.id(), entry.filemode_raw());
            path = old;
        }
        commit = parent;
        tree = parent_tree;
        earlier = true;
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SnapshotLine {
    pub git_line: usize,
    pub subrow: usize,
    pub parent: bool,
}

impl SnapshotLine {
    fn in_file(&self, rope: &Rope) -> usize {
        git_row_to_line(rope, self.git_line)
            .saturating_add(self.subrow)
            .min(rope.len_lines().saturating_sub(1))
    }
}

/// When the parent tab is already open we only need the position. Reconstruct
/// it from the two pinned blobs without running blame or transferring the file.
pub(crate) fn parent_line(
    target: &Revision,
    info: &Commit,
    line: SnapshotLine,
    limit: u64,
) -> Result<usize, String> {
    let repo = git2::Repository::discover(&target.workdir).map_err(|e| e.to_string())?;
    let read = |hash: &str, path: &std::path::Path| {
        let commit = repo
            .find_commit(git2::Oid::from_str(hash).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let tree = commit.tree().map_err(|e| e.to_string())?;
        tree_text(&repo, &tree, path, limit)?
            .map(|text| Rope::from_str(&text))
            .ok_or_else(|| "The file is absent from this revision.".to_string())
    };
    let original = read(&info.hash, &info.path)?;
    let parent = read(&target.hash, &target.path)?;
    Ok(map_line(&original, &parent, line.in_file(&original)))
}

/// Resolve the blamed commit first. Later commits and unsaved edits may have
/// shifted the selected line, and the previous file change can predate its parent.
pub(crate) fn prepare_line_snapshot(
    file: &std::path::Path,
    info: &Commit,
    source: Option<&Revision>,
    line: SnapshotLine,
    limit: u64,
    cancel: Option<&crate::background::CancellationToken>,
) -> Result<Snapshot, String> {
    let repo = git2::Repository::discover(source.map_or_else(
        || file.parent().unwrap_or(file),
        |revision| revision.workdir.as_path(),
    ))
    .map_err(|e| e.to_string())?;
    let commit = repo
        .find_commit(git2::Oid::from_str(&info.hash).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let working = source
        .map_or(file, |revision| &revision.working_file)
        .to_owned();
    let (revision, committed) = if line.parent {
        let parent = commit
            .parent(0)
            .map_err(|_| "The parent commit is unavailable. The repository may be shallow.")?;
        let tree = commit.tree().map_err(|e| e.to_string())?;
        let parent_tree = parent.tree().map_err(|e| e.to_string())?;
        let path = match parent_tree.get_path(&info.path) {
            Ok(_) => info.path.clone(),
            Err(error) if error.code() == git2::ErrorCode::NotFound => {
                renamed_from(&repo, &parent_tree, &tree, &info.path)?
                    .ok_or("This file did not exist in the parent commit.")?
            }
            Err(error) => return Err(error.to_string()),
        };
        let text = tree_text(&repo, &tree, &info.path, limit)?
            .ok_or("The file is absent from this commit.")?;
        (
            revision_for(&repo, &parent, path, working)?,
            Some(Rope::from_str(&text)),
        )
    } else {
        (
            revision_for(&repo, &commit, info.path.clone(), working)?,
            None,
        )
    };
    let mut snapshot = prepare_snapshot_cancellable(revision, 0, limit, cancel)?;
    let target = &snapshot.document.rope;
    snapshot.line = if let Some(original) = committed {
        map_line(&original, target, line.in_file(&original))
    } else {
        line.in_file(target)
    };
    Ok(snapshot)
}

pub(crate) fn prepare_snapshot(
    revision: Arc<Revision>,
    line: usize,
    limit: u64,
) -> Result<Snapshot, String> {
    prepare_snapshot_cancellable(revision, line, limit, None)
}

fn prepare_snapshot_cancellable(
    revision: Arc<Revision>,
    line: usize,
    limit: u64,
    cancel: Option<&crate::background::CancellationToken>,
) -> Result<Snapshot, String> {
    if cancel.is_some_and(|cancel| cancel.is_cancelled()) {
        return Err("Git blame cancelled".into());
    }
    let repo = git2::Repository::discover(&revision.workdir).map_err(|e| e.to_string())?;
    let commit = repo
        .find_commit(git2::Oid::from_str(&revision.hash).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    // Commit details supplies the tree coordinates. Resolve the real Git
    // directory, subject and date on the repository host, including over SSH.
    let revision = if revision.date.is_empty() && revision.summary.is_empty() {
        let working = revision
            .working_file
            .strip_prefix(&revision.workdir)
            .ok()
            .and_then(|path| repo.workdir().map(|root| root.join(path)))
            .unwrap_or_else(|| revision.working_file.clone());
        revision_for(&repo, &commit, revision.path.clone(), working)?
    } else {
        revision
    };
    let tree = commit.tree().map_err(|e| e.to_string())?;
    let text = tree_text(&repo, &tree, &revision.path, limit)?
        .ok_or("The file is absent from this revision.")?;
    let rope = Rope::from_str(&text);
    let line = line.min(rope.len_lines().saturating_sub(1));
    let document = Arc::new(prepare_cancellable(
        revision.file_path(),
        rope,
        None,
        Some(revision.clone()),
        cancel,
    ));
    let (previous_revision, previous_notice) =
        match previous_file_revision(&repo, &revision, cancel) {
            Ok(previous) => (previous, None),
            Err(notice) => (None, Some(notice)),
        };
    if cancel.is_some_and(|cancel| cancel.is_cancelled()) {
        return Err("Git blame cancelled".into());
    }
    Ok(Snapshot {
        revision,
        previous_revision,
        previous_notice,
        document,
        line,
    })
}

pub(crate) struct HistoryContents {
    pub file_path: PathBuf,
    pub hash: String,
    pub summary: String,
    pub before_label: String,
    pub after_label: String,
    pub before: String,
    pub after: String,
    pub line: usize,
    pub revision: Arc<Revision>,
    pub previous_revision: Option<Arc<Revision>>,
}

fn prepare_history_at(
    file_path: PathBuf,
    info: &Commit,
    line: usize,
    limit: u64,
    source: Option<&Revision>,
    algorithm: crate::diff_algorithm::DiffAlgorithm,
) -> Result<History, String> {
    read_history_at(file_path, info, line, limit, source)
        .map(|contents| prepare_history_contents(contents, algorithm))
}

pub(crate) fn read_history_at(
    file_path: PathBuf,
    info: &Commit,
    line: usize,
    limit: u64,
    source: Option<&Revision>,
) -> Result<HistoryContents, String> {
    let repo = git2::Repository::discover(source.map_or_else(
        || file_path.parent().unwrap_or(&file_path),
        |revision| revision.workdir.as_path(),
    ))
    .map_err(|error| error.to_string())?;
    let id = git2::Oid::from_str(&info.hash).map_err(|error| error.to_string())?;
    let commit = repo.find_commit(id).map_err(|error| error.to_string())?;
    let tree = commit.tree().map_err(|error| error.to_string())?;
    let after = tree_text(&repo, &tree, &info.path, limit)?
        .ok_or("The file is absent from this commit.")?;
    let working_file = source.map_or_else(
        || file_path.clone(),
        |revision| revision.working_file.clone(),
    );
    let revision = revision_for(&repo, &commit, info.path.clone(), working_file)?;
    let previous_revision = previous_file_revision(&repo, &revision, None)?;
    let before = if let Some(previous) = &previous_revision {
        let parent = repo
            .find_commit(git2::Oid::from_str(&previous.hash).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        tree_text(
            &repo,
            &parent.tree().map_err(|e| e.to_string())?,
            &previous.path,
            limit,
        )?
    } else {
        None
    };
    let existed = before.is_some();
    let before = before.unwrap_or_default();
    let before_label = if existed {
        format!(
            "Previous version · {}",
            previous_revision.as_ref().unwrap().short_hash()
        )
    } else {
        "Previous version · file did not exist".into()
    };
    Ok(HistoryContents {
        file_path,
        hash: info.hash.clone(),
        summary: info.summary.clone(),
        before_label,
        after_label: format!(
            "{} · {} · {}",
            info.hash.chars().take(7).collect::<String>(),
            info.date,
            info.summary
        ),
        line,
        before,
        after,
        revision,
        previous_revision,
    })
}

pub(crate) fn prepare_history_contents(
    source: HistoryContents,
    algorithm: crate::diff_algorithm::DiffAlgorithm,
) -> History {
    let HistoryContents {
        file_path,
        hash,
        summary,
        before_label,
        after_label,
        before,
        after,
        line,
        revision,
        previous_revision,
    } = source;
    let contents = Rope::from_str(&after);
    let line = git_row_to_line(&contents, line).min(contents.len_lines().saturating_sub(1));
    let diff = crate::background::PreparedDiffRefresh::new(
        before.into(),
        &after,
        contents.len_lines(),
        algorithm,
    );
    History {
        file_path,
        hash,
        summary,
        before_label,
        after_label,
        contents,
        line,
        revision,
        previous_revision,
        diff,
    }
}

fn map_line(source: &Rope, target: &Rope, line: usize) -> usize {
    let old: Vec<_> = source.lines().map(|line| line.to_string()).collect();
    let new: Vec<_> = target.lines().map(|line| line.to_string()).collect();
    let old_lines: Vec<_> = old.iter().map(String::as_str).collect();
    let new_lines: Vec<_> = new.iter().map(String::as_str).collect();
    let diff = similar::TextDiff::configure()
        .timeout(std::time::Duration::from_millis(250))
        .diff_slices(&old_lines, &new_lines);
    let result = diff
        .ops()
        .iter()
        .find(|op| op.old_range().contains(&line))
        .map_or(line, |op| {
            // Keep the offset within a replaced block. A newly inserted line
            // has no predecessor, so land at its insertion point.
            let target = op.new_range();
            target.start + (line - op.old_range().start).min(target.len().saturating_sub(1))
        });
    result.min(target.len_lines().saturating_sub(1))
}

fn git_subrow(rope: &Rope, line: usize) -> usize {
    let mut start = line;
    while start > 0 {
        let previous = rope.line(start - 1);
        if previous.chars().last() == Some('\n') {
            break;
        }
        start -= 1;
    }
    line - start
}

fn git_row_to_line(rope: &Rope, git_line: usize) -> usize {
    if git_line == 0 {
        return 0;
    }
    let (mut bytes, mut lines) = (0, 0);
    for chunk in rope.chunks() {
        for (offset, byte) in chunk.bytes().enumerate() {
            if byte == b'\n' {
                lines += 1;
                if lines == git_line {
                    return rope.byte_to_line(bytes + offset + 1);
                }
            }
        }
        bytes += chunk.len();
    }
    rope.len_lines().saturating_sub(1)
}

const INLINE_QUIET_PERIOD: Duration = Duration::from_secs(2);

fn pending_for_tab<'a>(
    app: &App,
    tab: &'a Tab,
    invalidated: bool,
    now: Instant,
) -> Option<(&'a crate::editor::Editor, Duration)> {
    let editor = &tab.editor;
    if !matches!(tab.kind, TabKind::File | TabKind::GitRevision)
        || editor.bg_loading
        || editor.encoding == "Binary"
        || editor.file_path.is_none()
        || (!invalidated && cached(app, editor).is_some())
    {
        return None;
    }
    let wait = if editor.blame.enabled {
        Duration::ZERO
    } else if !editor.large_file_mode
        && editor
            .blame
            .inline_candidate
            .is_some_and(|(_, line)| line == editor.cursor_line)
    {
        INLINE_QUIET_PERIOD.saturating_sub(now.saturating_duration_since(app.last_user_activity))
    } else {
        return None;
    };
    Some((editor, wait))
}

/// Only visible consumers request blame. An explicit rail takes priority over
/// automatic inline annotations, which wait for a quiet editor. Inspecting
/// demand never clones a rope, allocates a target list, or touches Git/the disk.
fn pending(app: &App, now: Instant) -> Option<(&crate::editor::Editor, Duration)> {
    if !app.source_control_enabled || app.bg_blame_running || crate::ui_inline_blame::obscured(app)
    {
        return None;
    }
    let mut target = app
        .tabs
        .get(app.active_tab)
        .and_then(|tab| pending_for_tab(app, tab, app.blame_requested_path.is_none(), now))
        .filter(|_| !app.should_render_diff_for_active_editor());
    if let Some(tree) = &app.split_tree {
        tree.visit_leaves(&mut |index| {
            if index == app.active_group {
                return;
            }
            let Some(group) = app.groups.get(index) else {
                return;
            };
            let Some(tab) = group.tabs.get(group.active_tab) else {
                return;
            };
            if let Some(candidate) = pending_for_tab(app, tab, false, now)
                && target.as_ref().is_none_or(|(editor, wait)| {
                    candidate.1 < *wait || (candidate.0.blame.enabled && !editor.blame.enabled)
                })
            {
                target = Some(candidate);
            }
        });
    }
    target
}

/// A single deadline for unmet visible demand. Loaded/hidden/unfocused views
/// and an in-flight worker have no timer, so idle sessions do not poll Git.
pub(crate) fn next_wait(app: &App, now: Instant) -> Option<Duration> {
    pending(app, now).map(|(_, wait)| wait)
}

pub(crate) fn refresh(app: &mut App) {
    // Restore the active cache alias when revisiting an unchanged file, without
    // requesting new analysis. Preserve explicit watcher invalidations (None).
    if app.blame_requested_path.is_some()
        && let Some(editor) = app.editor()
        && let Some(document) = cached(app, editor)
        && app.blame_requested_path.as_ref() != editor.file_path.as_ref()
    {
        let document = document.clone();
        app.blame_requested_path = Some(document.path.clone());
        app.blame_cache_key = document.key.clone();
        app.blame_cache = Some((document.path.clone(), document));
    }
    let Some((editor, wait)) = pending(app, Instant::now()) else {
        return;
    };
    if !wait.is_zero() {
        return;
    }
    let navigation_id = editor.navigation_id;
    let path = editor.file_path.clone().unwrap();
    let rope = editor.rope.clone();
    let large = editor.large_file_mode;
    let revision = editor.blame.revision.clone();
    if app
        .editor()
        .is_some_and(|editor| editor.navigation_id == navigation_id)
    {
        app.blame_requested_path = Some(path.clone());
    }
    let previous = app.blame_documents.get(&navigation_id).cloned();
    let sender = app.source_control_sender();
    app.bg_blame_running = true;
    let remote = app.remote_workspace.clone();
    let log = app.git_output();
    app.background.spawn("blame-cache", move || {
        if sender.is_cancelled() {
            return;
        }
        let operation = (remote.is_none() && !large)
            .then(|| crate::git_output::native(&log, "Read blame", &path));
        let document = if large {
            Document {
                path: path.clone(),
                revision,
                rope,
                key: None,
                lines: Vec::new(),
                commit_lines: Vec::new(),
                notice: Some("Git blame is paused in large-file mode.".into()),
            }
        } else if let Some(remote) = remote {
            remote.prepare_blame(path.clone(), rope, revision, sender.cancellation())
        } else {
            prepare_cancellable(
                path.clone(),
                rope,
                previous,
                revision,
                Some(sender.cancellation()),
            )
        };
        if let Some(operation) = &operation {
            if !sender.is_cancelled() {
                operation.completed(
                    document
                        .notice
                        .clone()
                        .unwrap_or_else(|| format!("{} lines prepared", document.lines.len())),
                );
            }
        }
        let _ = sender.send(BackgroundResult::BlameCache {
            navigation_id,
            file_path: path,
            document: Arc::new(document),
        });
    });
}
