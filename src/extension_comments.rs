//! Review comments published by extensions, and where they belong in a buffer.
//!
//! Threads refer to lines of a committed revision. The editor diffs that
//! revision's file against the live buffer, so threads stay with their code
//! through local edits and new comments go to the line the reviewer will see.
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    app::{App, TabKind},
    extension_services::{clean_line, clean_text},
};

pub(crate) const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_THREADS: usize = 5000;
const MAX_COMMENTS: usize = 20_000;
const MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Comment {
    pub id: String,
    pub author: String,
    #[serde(default)]
    pub time: String,
    pub text: String,
    /// Only the user can see it, so it can still be edited or deleted.
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Thread {
    pub id: String,
    /// Relative to the repository, with `/` separators.
    pub path: String,
    /// Line in the revision, from 1. Zero comments on the whole file.
    #[serde(default)]
    pub line: usize,
    #[serde(default)]
    pub unresolved: bool,
    pub comments: Vec<Comment>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CommentSet {
    /// Shown above each thread, such as the change and patch set.
    pub label: String,
    /// Commit whose lines the threads refer to.
    pub revision: String,
    /// Whether the user can add threads and replies.
    #[serde(default)]
    pub can_comment: bool,
    #[serde(default)]
    pub threads: Vec<Thread>,
    #[serde(skip)]
    pub root: PathBuf,
}

impl CommentSet {
    pub(crate) fn parse(json: &str, workspace: Option<&Path>) -> Result<Self, String> {
        let mut set: Self = serde_json::from_str(json).map_err(|error| error.to_string())?;
        if set.threads.len() > MAX_THREADS
            || set.threads.iter().map(|t| t.comments.len()).sum::<usize>() > MAX_COMMENTS
        {
            return Err("Too many comments".into());
        }
        if !matches!(set.revision.len(), 40 | 64)
            || !set.revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("The comment revision must be a full commit hash".into());
        }
        for thread in &mut set.threads {
            let relative = Path::new(&thread.path);
            if thread.comments.is_empty()
                || thread.path.is_empty()
                || thread.path.contains(['\\', ':'])
                || !relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err("Comment paths must be relative to the repository".into());
            }
            for comment in &mut thread.comments {
                comment.author = clean_line(&comment.author);
                comment.time = clean_line(&comment.time);
                comment.text = clean_text(comment.text.trim_end());
            }
        }
        set.label = clean_line(&set.label);
        set.root = repository(workspace)?
            .workdir()
            .ok_or("Comments need a repository with files")?
            .to_path_buf();
        Ok(set)
    }
}

/// What a user did to a thread, delivered to the extension that published it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub(crate) enum Event {
    Create {
        revision: String,
        path: String,
        line: usize,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Reply {
        thread: String,
        text: String,
        unresolved: bool,
    },
    Edit {
        thread: String,
        comment: String,
        text: String,
    },
    Delete {
        thread: String,
        comment: String,
    },
    /// The user signed in, approved new code or signed out.
    AccountChanged {
        service: String,
    },
}

impl Event {
    /// Only real edits may change anything on a service.
    pub(crate) fn user_action(&self) -> bool {
        !matches!(self, Self::AccountChanged { .. })
    }
}

fn repository(workspace: Option<&Path>) -> Result<git2::Repository, String> {
    let root = workspace.ok_or("Open a folder first")?;
    if crate::remote::workspace::is_view_key(root) {
        return Err("Remote folders are not supported yet".into());
    }
    git2::Repository::discover(root).map_err(|_| "This folder is not in a Git repository".into())
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Remote {
    name: String,
    host: String,
    path: String,
}

#[derive(Serialize)]
struct RepositoryInfo {
    head: String,
    branch: Option<String>,
    message: String,
    remotes: Vec<Remote>,
}

/// Only the host and path. Remote URLs can contain passwords and tokens.
fn remote(name: &str, address: &str) -> Option<Remote> {
    let (host, path) = if address.contains("://") {
        let url = url::Url::parse(address).ok()?;
        if !matches!(url.scheme(), "https" | "http" | "ssh" | "git") {
            return None;
        }
        (url.host_str()?.to_owned(), url.path().to_owned())
    } else {
        // `user@host:path`, unless the colon ends a Windows drive letter.
        let (login, path) = address.split_once(':')?;
        let host = login.rsplit('@').next()?;
        if host.len() < 2 || host.contains(['/', '\\']) {
            return None;
        }
        (host.to_owned(), path.split(['?', '#']).next()?.to_owned())
    };
    Some(Remote {
        name: name.to_owned(),
        host: host.to_ascii_lowercase(),
        path: path.trim_matches('/').trim_end_matches(".git").to_owned(),
    })
}

pub(crate) fn repository_info(workspace: Option<&Path>) -> Result<Vec<u8>, String> {
    let repository = repository(workspace)?;
    let head = repository
        .head()
        .map_err(|_| "The repository has no commits yet")?;
    let commit = head
        .peel_to_commit()
        .map_err(|_| "The repository has no commits yet")?;
    let mut remotes = Vec::new();
    for name in repository
        .remotes()
        .map_err(|error| error.to_string())?
        .iter()
        .flatten()
        .take(16)
    {
        if let Ok(found) = repository.find_remote(name)
            && let Some(found) = found.url().and_then(|url| remote(name, url))
        {
            remotes.push(found);
        }
    }
    serde_json::to_vec(&RepositoryInfo {
        head: commit.id().to_string(),
        branch: head
            .is_branch()
            .then(|| head.shorthand().map(str::to_owned))
            .flatten(),
        message: String::from_utf8_lossy(commit.message_bytes())
            .chars()
            .take(64 * 1024)
            .collect(),
        remotes,
    })
    .map_err(|error| error.to_string())
}

/// Equal line ranges shared by a revision's file and the buffer.
#[derive(Clone, Debug, Default)]
struct LineMap {
    /// Start in the revision, start in the buffer, length. From zero, sorted.
    equal: Vec<(usize, usize, usize)>,
    buffer_lines: usize,
}

impl LineMap {
    fn new(base: &str, buffer: &str) -> Self {
        // Checkouts may convert line endings; only the content matters here.
        fn lines(text: &str) -> Vec<&str> {
            text.split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line))
                .collect()
        }
        let (base, buffer) = (lines(base), lines(buffer));
        let equal = similar::capture_diff_slices_deadline(
            similar::Algorithm::Patience,
            &base,
            &buffer,
            Some(Instant::now() + Duration::from_secs(2)),
        )
        .into_iter()
        .filter_map(|op| match op {
            similar::DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => Some((old_index, new_index, len)),
            _ => None,
        })
        .collect();
        Self {
            equal,
            buffer_lines: buffer.len(),
        }
    }

    /// The buffer line, and whether it still holds the commented text.
    fn to_buffer(&self, line: usize) -> (usize, bool) {
        let index = self.equal.partition_point(|&(base, _, _)| base <= line);
        let Some(&(base, buffer, len)) = index.checked_sub(1).map(|i| &self.equal[i]) else {
            return (0, false);
        };
        if line < base + len {
            (buffer + line - base, true)
        } else {
            // Changed or removed: the first line after the last shared one.
            (
                (buffer + len).min(self.buffer_lines.saturating_sub(1)),
                false,
            )
        }
    }

    fn to_revision(&self, line: usize) -> Option<usize> {
        self.equal
            .iter()
            .find(|&&(_, buffer, len)| (buffer..buffer + len).contains(&line))
            .map(|&(base, buffer, _)| base + line - buffer)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Key {
    file: PathBuf,
    root: PathBuf,
    revision: String,
    document: u64,
    version: u64,
}

impl Key {
    fn same_target(&self, other: &Self) -> bool {
        self.file == other.file && self.root == other.root && self.revision == other.revision
    }
}

/// Background result: the file's place in the repository and its line map.
pub(crate) struct Mapped {
    key: Key,
    relative: Option<String>,
    /// `None` when this clone lacks the commit: lines are then approximate.
    lines: Option<LineMap>,
}

fn map(key: Key, buffer: &ropey::Rope) -> Mapped {
    let relative = crate::app_git::repository_relative_path(&key.root, &key.file)
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    let lines = relative.as_ref().and_then(|relative| {
        if buffer.len_bytes() > MAX_DIFF_BYTES {
            return None;
        }
        let repository = git2::Repository::open(&key.root).ok()?;
        let commit = git2::Oid::from_str(&key.revision).ok()?;
        let tree = repository.find_commit(commit).ok()?.tree().ok()?;
        let entry = tree.get_path(Path::new(relative)).ok()?;
        let blob = repository.find_blob(entry.id()).ok()?;
        if blob.is_binary() || blob.size() > MAX_DIFF_BYTES {
            return None;
        }
        Some(LineMap::new(
            &String::from_utf8_lossy(blob.content()),
            &buffer.to_string(),
        ))
    });
    Mapped {
        key,
        relative,
        lines,
    }
}

#[derive(Default)]
pub(crate) struct Maps {
    ready: Vec<Mapped>,
    running: Option<Key>,
    /// Rows drawn with a comment this frame: hit area and buffer line.
    pub(crate) hits: Vec<(ratatui::layout::Rect, usize)>,
}

impl Maps {
    pub(crate) fn finish(&mut self, mapped: Mapped) {
        self.running = None;
        self.ready.retain(|old| !old.key.same_target(&mapped.key));
        self.ready.push(mapped);
        // Enough for every visible pane; others are mapped again when shown.
        if self.ready.len() > 16 {
            self.ready.remove(0);
        }
    }
}

/// A thread at its place in an open buffer.
#[derive(Clone)]
pub(crate) struct Placed {
    pub extension: String,
    pub set: Arc<CommentSet>,
    pub thread: usize,
    pub line: usize,
    /// False when the commented text changed or the place is a guess.
    pub exact: bool,
}

impl Placed {
    pub(crate) fn thread(&self) -> &Thread {
        &self.set.threads[self.thread]
    }
}

/// Threads of one open file, in buffer order.
pub(crate) fn placed(app: &App, file: &Path) -> Vec<Placed> {
    let mut placed = Vec::new();
    for (extension, set) in app.extension_manager.comment_sets() {
        let Some(mapped) = app.comment_maps.ready.iter().find(|mapped| {
            mapped.key.file == file
                && mapped.key.revision == set.revision
                && mapped.key.root == set.root
        }) else {
            continue;
        };
        let Some(relative) = &mapped.relative else {
            continue;
        };
        for (thread, data) in set.threads.iter().enumerate() {
            if data.path != *relative {
                continue;
            }
            let (line, exact) = match (data.line.checked_sub(1), &mapped.lines) {
                (None, _) => (0, true),
                (Some(line), Some(lines)) => lines.to_buffer(line),
                (Some(line), None) => (line, false),
            };
            placed.push(Placed {
                extension: extension.to_owned(),
                set: set.clone(),
                thread,
                line,
                exact,
            });
        }
    }
    placed.sort_by_key(|item| item.line);
    placed
}

/// Where a new comment on `line` of the active file would go.
pub(crate) fn new_target(
    app: &App,
    line: usize,
) -> Result<(String, Arc<CommentSet>, Event), String> {
    let file = app
        .editor()
        .and_then(|editor| editor.file_path.clone())
        .ok_or("Open a file first")?;
    let mut reason = "No review is open for this file";
    for (extension, set) in app.extension_manager.comment_sets() {
        if !set.can_comment {
            continue;
        }
        let Some(mapped) = app.comment_maps.ready.iter().find(|mapped| {
            mapped.key.file == file
                && mapped.key.revision == set.revision
                && mapped.key.root == set.root
        }) else {
            continue;
        };
        let current = app.editor().is_some_and(|editor| {
            mapped.key.document == editor.navigation_id
                && mapped.key.version == editor.content_version
        });
        let (Some(path), Some(lines)) = (&mapped.relative, &mapped.lines) else {
            reason = "The reviewed version of this file is not in this clone";
            continue;
        };
        if !current {
            reason = "Still matching this file to the review. Try again in a moment";
            continue;
        }
        let Some(line) = lines.to_revision(line) else {
            reason =
                "This line is not in the reviewed version, so nobody else could see the comment";
            continue;
        };
        return Ok((
            extension.to_owned(),
            set.clone(),
            Event::Create {
                revision: set.revision.clone(),
                path: path.clone(),
                line: line + 1,
                text: String::new(),
            },
        ));
    }
    Err(reason.into())
}

/// Keep visible files mapped. Returns whether stale state was dropped.
pub(crate) fn poll(app: &mut App) -> bool {
    let sets: Vec<(PathBuf, String)> = app
        .extension_manager
        .comment_sets()
        .map(|(_, set)| (set.root.clone(), set.revision.clone()))
        .collect();
    let had_maps = !app.comment_maps.ready.is_empty();
    app.comment_maps.ready.retain(|mapped| {
        sets.iter()
            .any(|(root, revision)| *root == mapped.key.root && *revision == mapped.key.revision)
    });
    if sets.is_empty() {
        return had_maps;
    }
    if app.comment_maps.running.is_some() || app.remote_workspace.is_some() {
        return false;
    }
    let next = app
        .tabs
        .get(app.active_tab)
        .into_iter()
        .chain(
            app.groups
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != app.active_group)
                .filter_map(|(_, group)| group.tabs.get(group.active_tab)),
        )
        .filter(|tab| tab.kind == TabKind::File && !tab.editor.bg_loading)
        .filter_map(|tab| Some((tab.editor.file_path.clone()?, &tab.editor)))
        .find_map(|(file, editor)| {
            sets.iter().find_map(|(root, revision)| {
                let key = Key {
                    file: file.clone(),
                    root: root.clone(),
                    revision: revision.clone(),
                    document: editor.navigation_id,
                    version: editor.content_version,
                };
                // Two panes may show one file; either view's map serves both.
                let known = app.comment_maps.ready.iter().any(|mapped| {
                    mapped.key.same_target(&key) && mapped.key.version == key.version
                });
                (!known).then(|| (key, editor.rope.clone()))
            })
        });
    if let Some((key, rope)) = next {
        app.comment_maps.running = Some(key.clone());
        let sender = app.background.sender.clone();
        app.background.spawn("comment-lines", move || {
            let mapped = Box::new(map(key, &rope));
            // Error OK: receiver dropped means the editor is closing
            let _ = sender.send(crate::background::BackgroundResult::CommentLines(mapped));
        });
    }
    false
}

/// Threads per repository file, for moving through a whole review.
pub(crate) fn files_with_threads(app: &App) -> Vec<PathBuf> {
    let mut files: HashMap<PathBuf, ()> = HashMap::new();
    for (_, set) in app.extension_manager.comment_sets() {
        for thread in &set.threads {
            files.insert(set.root.join(&thread.path), ());
        }
    }
    let mut files: Vec<_> = files.into_keys().filter(|path| path.is_file()).collect();
    files.sort();
    files
}

#[cfg(test)]
#[path = "extension_comments_tests.rs"]
pub(crate) mod tests;
