use crate::app::{App, AutoSaveMode, GitFileChange};
use crate::app_git_display::{
    compute_line_diff, compute_worktree_line_diffs, map_worktree_line_to_index_line,
    parse_git_file_patch, select_patch_hunk,
};
use crate::app_ui_state::BINARY_DIFF_MESSAGE;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[path = "app_git_changes.rs"]
pub(crate) mod changes;

#[path = "app_git_refresh.rs"]
pub(crate) mod refresh;

#[path = "app_git_watcher.rs"]
pub(crate) mod watcher;

#[cfg(test)]
#[path = "app_git_untracked_directory_tests.rs"]
mod untracked_directory_tests;

#[cfg(test)]
#[path = "app_git_untracked_line_tests.rs"]
mod untracked_line_tests;

pub(crate) struct SourceControlStatusSnapshot<P = String> {
    pub operation: Option<crate::git_operation::State>,
    pub files: Vec<GitFileChange<P>>,
    pub workdir: Option<PathBuf>,
    pub repository_found: bool,
    pub branch: String,
    pub error: Option<crate::git_trust::Failure>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct GitCommitRequest {
    pub root: PathBuf,
    pub message: String,
}

pub(crate) fn ignore_working_copies(repo: &git2::Repository) -> Result<(), git2::Error> {
    // Only this repository handle is affected; never edit the user's ignores.
    repo.add_ignore_rule(&format!(
        "{}*/\n{}",
        crate::formatters::TEMP_DIR_PREFIX,
        crate::fs_ops::COPY_TEMP_GIT_IGNORE
    ))
}

pub(crate) fn commit_repository(
    root: &Path,
    message: &str,
    stage_all: bool,
) -> Result<crate::background::GitActionOutcome, String> {
    let repo = git2::Repository::open(root).map_err(|error| error.to_string())?;
    if crate::git_operation::read(&repo)?.is_some() {
        return Err("Use Continue in Source Control to finish the current Git operation.".into());
    }
    let sig = repo
        .signature()
        .or_else(|_| git2::Signature::now("VTCode User", "user@vtcode.dev"))
        .map_err(|error| error.to_string())?;
    let parent = match repo.head() {
        Ok(head) => Some(head.peel_to_commit().map_err(|error| error.to_string())?),
        Err(error)
            if matches!(
                error.code(),
                git2::ErrorCode::NotFound | git2::ErrorCode::UnbornBranch
            ) =>
        {
            None
        }
        Err(error) => return Err(error.to_string()),
    };
    let mut index = repo.index().map_err(|error| error.to_string())?;
    if index.has_conflicts() {
        return Err("Resolve merge conflicts before committing".into());
    }
    if stage_all {
        if let Some(result) = crate::git_tasks::stage_all_with_git(&repo) {
            result?;
            index.read(true).map_err(|error| error.to_string())?;
        } else {
            ignore_working_copies(&repo).map_err(|error| error.to_string())?;
            index
                .add_all(std::iter::once("*"), git2::IndexAddOption::DEFAULT, None)
                .map_err(|error| error.to_string())?;
        }
    }
    let tree_oid = index.write_tree().map_err(|error| error.to_string())?;
    let tree = repo
        .find_tree(tree_oid)
        .map_err(|error| error.to_string())?;
    // Recheck the actual index: files may have been reverted while the
    // confirmation was open or the displayed status may be out of date.
    if parent
        .as_ref()
        .map_or(tree.is_empty(), |parent| parent.tree_id() == tree_oid)
    {
        if stage_all {
            return Err("No changes to commit".into());
        }
        return Ok(crate::background::GitActionOutcome {
            stage_all_commit_request: Some(GitCommitRequest {
                root: root.to_path_buf(),
                message: message.to_owned(),
            }),
            ..Default::default()
        });
    }
    if stage_all {
        index.write().map_err(|error| error.to_string())?;
    }
    let hooks = crate::git_commit::Hooks::new(&repo, sig.clone())?;
    let prepared = hooks.prepare(message.as_bytes(), false)?;
    let prepared = std::str::from_utf8(&prepared).map_err(|error| error.to_string())?;
    // A hook may have staged generated or formatted files.
    index.read(true).map_err(|error| error.to_string())?;
    let tree = repo
        .find_tree(index.write_tree().map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    if parent
        .as_ref()
        .map_or(tree.is_empty(), |parent| parent.tree_id() == tree.id())
    {
        return Err("No changes to commit".into());
    }
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, prepared, &tree, &parents)
        .map_err(|error| error.to_string())?;
    let mut notice = format!("Committed: {prepared}");
    hooks.finish(&mut notice, None);
    Ok(crate::background::GitActionOutcome {
        message: notice,
        refresh_log: true,
        refresh_line_status: true,
        clear_commit_message: Some(GitCommitRequest {
            root: root.to_path_buf(),
            message: message.to_owned(),
        }),
        ..Default::default()
    })
}

pub(crate) fn diff_blob_content(blob: &git2::Blob<'_>) -> Result<String, String> {
    if blob.is_binary() {
        return Err(BINARY_DIFF_MESSAGE.into());
    }
    Ok(String::from_utf8_lossy(blob.content()).into_owned())
}

// Preserve a missing Git entry separately from a tracked file with empty contents.
pub(crate) fn head_file_content(
    repo: &git2::Repository,
    relative: &Path,
    staged: bool,
) -> Result<Option<std::sync::Arc<str>>, String> {
    blob_file_content(repo, head_file_id(repo, relative, staged)?)
}

pub(crate) fn head_file_id(
    repo: &git2::Repository,
    relative: &Path,
    staged: bool,
) -> Result<Option<git2::Oid>, String> {
    let tree = match repo.head().and_then(|head| head.peel_to_tree()) {
        Ok(tree) => tree,
        Err(error)
            if matches!(
                error.code(),
                git2::ErrorCode::NotFound | git2::ErrorCode::UnbornBranch
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(format!("Cannot read HEAD: {error}")),
    };
    // Rename detection compares the whole index and can open every added and
    // deleted blob. Existing HEAD paths cannot be rename destinations with
    // these options; resolve the usual modified-file case directly.
    match tree.get_path(relative) {
        Ok(entry) => return Ok(Some(entry.id())),
        Err(error) if error.code() == git2::ErrorCode::NotFound => {
            if !staged {
                return Ok(None);
            }
        }
        Err(error) => return Err(format!("Cannot read Git tree entry: {error}")),
    }
    let original_path = if staged {
        let mut diff = repo
            .diff_tree_to_index(Some(&tree), None, None)
            .map_err(|error| format!("Cannot compare HEAD and index: {error}"))?;
        diff.find_similar(Some(git2::DiffFindOptions::new().renames(true)))
            .map_err(|error| format!("Cannot detect staged moves: {error}"))?;
        diff.deltas().find_map(|delta| {
            (delta.status() == git2::Delta::Renamed && delta.new_file().path() == Some(relative))
                .then(|| delta.old_file().path().map(Path::to_path_buf))
                .flatten()
        })
    } else {
        None
    };
    let entry = match tree.get_path(original_path.as_deref().unwrap_or(relative)) {
        Ok(entry) => entry,
        Err(error) if error.code() == git2::ErrorCode::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(format!("Cannot read Git tree entry: {error}")),
    };
    Ok(Some(entry.id()))
}

pub(crate) fn index_file_content(
    repo: &git2::Repository,
    relative: &Path,
) -> Result<Option<std::sync::Arc<str>>, String> {
    blob_file_content(repo, index_file_id(repo, relative)?)
}

/// Conflict entries have stages 1/2/3 instead of a normal index snapshot.
/// Compare line decorations against ours, or the ancestor/incoming version
/// when ours was deleted. Missing stage 0 must not turn the whole file into
/// an addition. Unmerged stages are not staged changes against HEAD.
pub(crate) fn line_diff_index_content(
    repo: &git2::Repository,
    relative: &Path,
) -> Result<(Option<std::sync::Arc<str>>, bool), String> {
    let (id, conflicted) = line_diff_index_id(repo, relative)?;
    Ok((blob_file_content(repo, id)?, conflicted))
}

/// The index blob used as the line-diff baseline, and whether it is a
/// conflict stage (the available conflict baseline) rather than stage 0.
pub(crate) fn line_diff_index_id(
    repo: &git2::Repository,
    relative: &Path,
) -> Result<(Option<git2::Oid>, bool), String> {
    let index = repo
        .index()
        .map_err(|error| format!("Cannot read Git index: {error}"))?;
    let normal = index.get_path(relative, 0);
    let conflict = normal
        .is_none()
        .then(|| {
            [2, 1, 3]
                .into_iter()
                .find_map(|stage| index.get_path(relative, stage))
        })
        .flatten();
    let conflicted = conflict.is_some();
    let id = normal
        .or(conflict)
        .filter(|entry| {
            entry.flags_extended & git2::IndexEntryExtendedFlag::INTENT_TO_ADD.bits() == 0
        })
        .map(|entry| entry.id);
    Ok((id, conflicted))
}

pub(crate) fn index_file_id(
    repo: &git2::Repository,
    relative: &Path,
) -> Result<Option<git2::Oid>, String> {
    let index = repo
        .index()
        .map_err(|error| format!("Cannot read Git index: {error}"))?;
    let Some(entry) = index.get_path(relative, 0) else {
        return Ok(None);
    };
    // `git add -N` records a placeholder, not a staged version of the new file.
    if entry.flags_extended & git2::IndexEntryExtendedFlag::INTENT_TO_ADD.bits() != 0 {
        return Ok(None);
    }
    Ok(Some(entry.id))
}

pub(crate) fn blob_file_content(
    repo: &git2::Repository,
    id: Option<git2::Oid>,
) -> Result<Option<std::sync::Arc<str>>, String> {
    let Some(id) = id else {
        return Ok(None);
    };
    let blob = repo
        .find_blob(id)
        .map_err(|error| format!("Cannot read Git blob: {error}"))?;
    diff_blob_content(&blob).map(|content| Some(content.into()))
}

pub(crate) fn repository_relative_path(workdir: &Path, file_path: &Path) -> Option<PathBuf> {
    if let Some(relative) = crate::native_paths::strip_spelling_prefix(file_path, workdir) {
        // On Unix the prefix can match even when the remaining path contains
        // `..`. Git index lookups need the resolved repository-relative path.
        if !relative
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        {
            return Some(relative.to_path_buf());
        }
    }

    // A workspace opened as `.` (or through a path containing `..`) does not
    // have the same lexical spelling as libgit2's worktree path. Compare their
    // canonical forms so tracked files still receive gutter decorations.
    let canonical_workdir = std::fs::canonicalize(workdir).ok()?;
    if let Some(relative) =
        crate::native_paths::strip_spelling_prefix(file_path, &canonical_workdir)
        && !relative
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Some(relative.to_owned());
    }
    let canonical_file = std::fs::canonicalize(file_path).ok().or_else(|| {
        // Whole directories can be deleted too. Resolve the nearest surviving
        // ancestor, then normalize only the missing suffix before checking that
        // it still belongs to the worktree. No missing directory must be opened.
        let absolute = if file_path.is_absolute() {
            file_path.to_owned()
        } else {
            std::env::current_dir().ok()?.join(file_path)
        };
        let mut ancestor = absolute.as_path();
        let mut suffix = Vec::new();
        loop {
            match std::fs::canonicalize(ancestor) {
                Ok(mut resolved) => {
                    for part in suffix.iter().rev() {
                        if part == std::ffi::OsStr::new("..") {
                            if !resolved.pop() {
                                return None;
                            }
                        } else if part != std::ffi::OsStr::new(".") {
                            resolved.push(part);
                        }
                    }
                    return Some(resolved);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
            let part = ancestor.components().next_back()?;
            if !matches!(
                part,
                std::path::Component::Normal(_)
                    | std::path::Component::ParentDir
                    | std::path::Component::CurDir
            ) {
                return None;
            }
            suffix.push(part.as_os_str().to_os_string());
            ancestor = ancestor.parent()?;
        }
    })?;
    canonical_file
        .strip_prefix(canonical_workdir)
        .ok()
        .map(Path::to_path_buf)
}

#[cfg(test)]
fn collect_source_control_status(root: PathBuf) -> SourceControlStatusSnapshot {
    collect_source_control_status_with_progress(root, || {})
}

#[cfg(test)]
fn collect_source_control_status_with_progress(
    root: PathBuf,
    repository_found_callback: impl FnOnce(),
) -> SourceControlStatusSnapshot {
    collect_source_control_status_cancellable(
        root,
        repository_found_callback,
        &crate::background::CancellationToken::new(),
    )
}

#[cfg(test)]
pub(crate) fn collect_source_control_status_cancellable(
    root: PathBuf,
    repository_found_callback: impl FnOnce(),
    cancel: &crate::background::CancellationToken,
) -> SourceControlStatusSnapshot {
    collect_source_control_status_with_paths(
        root,
        repository_found_callback,
        cancel,
        true,
        |path| path.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
pub(crate) fn collect_source_control_status_with_paths<P: Ord>(
    root: PathBuf,
    repository_found_callback: impl FnOnce(),
    cancel: &crate::background::CancellationToken,
    include_untracked: bool,
    format_path: impl Fn(&Path) -> P,
) -> SourceControlStatusSnapshot<P> {
    collect_source_control_status_impl(
        root,
        repository_found_callback,
        cancel,
        format_path,
        &mut None,
        include_untracked,
        false,
    )
}

fn collect_source_control_status_impl<P: Ord>(
    root: PathBuf,
    repository_found_callback: impl FnOnce(),
    cancel: &crate::background::CancellationToken,
    format_path: impl Fn(&Path) -> P,
    changed: &mut Option<refresh::WorktreePaths>,
    include_untracked: bool,
    revalidate: bool,
) -> SourceControlStatusSnapshot<P> {
    if cancel.is_cancelled() {
        return SourceControlStatusSnapshot {
            operation: None,
            files: Vec::new(),
            workdir: None,
            repository_found: false,
            branch: String::new(),
            error: None,
        };
    }
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let repo = match git2::Repository::discover(&root) {
        Ok(repo) => repo,
        Err(cause) => {
            return SourceControlStatusSnapshot {
                operation: None,
                files: Vec::new(),
                workdir: None,
                repository_found: false,
                branch: String::new(),
                error: crate::git_trust::Failure::opening(&root, &cause),
            };
        }
    };
    repository_found_callback();
    read_source_control_status(
        &repo,
        &root,
        cancel,
        format_path,
        changed,
        include_untracked,
        revalidate,
    )
}

pub(crate) fn read_source_control_status<P: Ord>(
    repo: &git2::Repository,
    root: &Path,
    cancel: &crate::background::CancellationToken,
    format_path: impl Fn(&Path) -> P,
    changed: &mut Option<refresh::WorktreePaths>,
    include_untracked: bool,
    revalidate: bool,
) -> SourceControlStatusSnapshot<P> {
    let mut files = Vec::new();
    let workdir = repo
        .workdir()
        .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned()));
    let repository_found = true;
    let mut branch = String::new();
    let mut error = None;
    let mut operation = None;

    {
        if cancel.is_cancelled() {
            return SourceControlStatusSnapshot {
                operation,
                files,
                workdir,
                repository_found,
                branch,
                error,
            };
        }
        match crate::git_repositories::branch_name(repo) {
            Ok(name) => branch = name,
            Err(cause) => {
                return SourceControlStatusSnapshot {
                    operation,
                    files,
                    workdir,
                    repository_found,
                    branch,
                    error: Some(crate::git_trust::Failure::reading(root, cause)),
                };
            }
        }

        if crate::git_operation::in_progress(repo) {
            *changed = None;
        }

        // Let Git collapse only directories with no indexed descendants.
        let _ = ignore_working_copies(repo);
        let mut status_paths = if let Some(changed) = changed.as_mut() {
            // Use Git's policy, including case-sensitive Windows worktrees,
            // when merging cached paths after this read.
            changed.set_ignore_case(
                repo.config()
                    .and_then(|config| config.get_bool("core.ignorecase"))
                    .unwrap_or(cfg!(windows)),
            );
            // Filter before expanding untracked directory scopes. Otherwise an
            // ignored object file can widen into a traversal of all build output.
            let mut relevant = changed.relevant(repo, include_untracked);
            if include_untracked {
                relevant.expand_untracked_directories(repo);
            }
            let ignore_case = changed.ignore_case();
            *changed = refresh::WorktreePaths::new(
                changed
                    .paths
                    .iter()
                    .chain(&relevant.paths)
                    .cloned()
                    .collect(),
            );
            changed.set_ignore_case(ignore_case);
            Some(relevant)
        } else {
            None
        };
        if status_paths
            .as_ref()
            .is_some_and(|paths| paths.paths.is_empty())
        {
            return SourceControlStatusSnapshot {
                operation,
                files,
                workdir,
                repository_found,
                branch,
                error,
            };
        }
        // libgit2 can omit collapsed directory rows with wildcard characters
        // in a scoped lookup, even with literal matching enabled.
        let literal_directory = include_untracked
            && workdir
                .as_ref()
                .zip(status_paths.as_ref())
                .is_some_and(|(workdir, paths)| {
                    paths.paths.iter().any(|path| {
                        path.as_os_str().as_encoded_bytes().iter().any(|byte| {
                            matches!(byte, b'*' | b'?' | b'[') || (!cfg!(windows) && *byte == b'\\')
                        }) && workdir.join(path).is_dir()
                    })
                });
        if revalidate || literal_directory {
            *changed = None;
            status_paths = None;
        }
        let mut options = git2::StatusOptions::new();
        options
            .show(if changed.is_some() {
                git2::StatusShow::Workdir
            } else {
                git2::StatusShow::IndexAndWorkdir
            })
            .include_untracked(include_untracked)
            .recurse_untracked_dirs(false)
            .renames_head_to_index(changed.is_none());
        if let Some(changed) = status_paths {
            options.disable_pathspec_match(true);
            for path in &changed.paths {
                options.pathspec(path);
            }
        }

        #[cfg(test)]
        refresh::STATUS_READS.with(|count| count.set(count.get() + 1));
        let native = if changed.is_none() && crate::git_status::prefer_native(repo) {
            crate::git_status::read(repo, include_untracked, cancel, &format_path)
        } else {
            Ok(None)
        };
        let statuses = match native {
            Ok(Some(native)) => {
                files = native;
                None
            }
            Ok(None) => match repo.statuses(Some(&mut options)) {
                Ok(statuses) => Some(statuses),
                Err(cause) => {
                    error = Some(crate::git_trust::Failure::reading(root, cause));
                    None
                }
            },
            Err(cause) => {
                error = Some(crate::git_trust::Failure::reading(root, cause));
                None
            }
        };
        if let Some(statuses) = statuses {
            let index = repo.index().ok();
            for entry in statuses.iter() {
                if cancel.is_cancelled() {
                    break;
                }
                let status = entry.status();
                if status.contains(git2::Status::CONFLICTED) {
                    let path = entry
                        .head_to_index()
                        .or_else(|| entry.index_to_workdir())
                        .and_then(|delta| {
                            delta.new_file().path().or_else(|| delta.old_file().path())
                        });
                    if let Some(path) = path {
                        files.push(GitFileChange {
                            directory: false,
                            path: format_path(path),
                            original_path: None,
                            status: changes::conflict_status(
                                repo,
                                index.as_ref(),
                                workdir.as_deref(),
                                path,
                                cancel,
                            ),
                            staged: false,
                        });
                    }
                    continue;
                }
                for staged in [true, false] {
                    let (delta, flags): (_, &[(git2::Status, char)]) = if staged {
                        (
                            entry.head_to_index(),
                            &[
                                (git2::Status::INDEX_RENAMED, 'R'),
                                (git2::Status::INDEX_NEW, 'A'),
                                (git2::Status::INDEX_DELETED, 'D'),
                                (git2::Status::INDEX_MODIFIED, 'M'),
                                (git2::Status::INDEX_TYPECHANGE, 'M'),
                            ],
                        )
                    } else {
                        (
                            entry.index_to_workdir(),
                            &[
                                (git2::Status::WT_NEW, '?'),
                                (git2::Status::WT_DELETED, 'D'),
                                (git2::Status::WT_MODIFIED, 'M'),
                                (git2::Status::WT_TYPECHANGE, 'M'),
                            ],
                        )
                    };
                    let Some((_, marker)) = flags.iter().find(|(flag, _)| status.contains(*flag))
                    else {
                        continue;
                    };
                    let Some(delta) = delta else {
                        continue;
                    };
                    let old_file = delta.old_file();
                    let new_file = delta.new_file();
                    let Some(path) = new_file.path().or_else(|| old_file.path()) else {
                        continue;
                    };
                    let intent_to_add = status.contains(git2::Status::INDEX_NEW)
                        && index
                            .as_ref()
                            .and_then(|index| index.get_path(path, 0))
                            .is_some_and(|entry| {
                                entry.flags_extended
                                    & git2::IndexEntryExtendedFlag::INTENT_TO_ADD.bits()
                                    != 0
                            });
                    if intent_to_add && staged {
                        continue;
                    }
                    let marker = if intent_to_add && *marker == 'M' {
                        'A'
                    } else {
                        *marker
                    };
                    let directory = marker == '?'
                        && path
                            .as_os_str()
                            .as_encoded_bytes()
                            .last()
                            .is_some_and(|byte| *byte == b'/' || cfg!(windows) && *byte == b'\\');
                    let normalized;
                    let path = if directory {
                        normalized = path.components().collect::<PathBuf>();
                        normalized.as_path()
                    } else {
                        path
                    };
                    files.push(GitFileChange {
                        directory,
                        path: format_path(path),
                        original_path: if marker == 'R' {
                            old_file.path().map(&format_path)
                        } else {
                            None
                        },
                        status: marker,
                        staged,
                    });
                }
            }
        }
    }

    if error.is_none() && !cancel.is_cancelled() {
        match crate::git_operation::read_with_changes(repo, &files) {
            Ok(value) => operation = value,
            Err(cause) => error = Some(crate::git_trust::Failure::reading(root, cause)),
        }
    }
    let group = |file: &GitFileChange<P>| {
        if file.is_unmerged() {
            0
        } else if file.staged {
            1
        } else if file.status == '?' {
            3
        } else {
            2
        }
    };
    files.sort_unstable_by(|a, b| group(a).cmp(&group(b)).then(a.path.cmp(&b.path)));
    SourceControlStatusSnapshot {
        operation,
        files,
        workdir,
        repository_found,
        branch,
        error,
    }
}

impl App {
    pub(crate) fn run_git_action_async(
        &mut self,
        worker_name: &'static str,
        action: &'static str,
        job: impl FnOnce(PathBuf) -> Result<crate::background::GitActionOutcome, String>
        + Send
        + 'static,
    ) {
        let root = self.source_control_root().to_owned();
        self.run_git_action_at_async(root, worker_name, action, job);
    }

    pub(crate) fn run_git_action_at_async(
        &mut self,
        root: PathBuf,
        worker_name: &'static str,
        action: &'static str,
        job: impl FnOnce(PathBuf) -> Result<crate::background::GitActionOutcome, String>
        + Send
        + 'static,
    ) -> bool {
        if !self.source_control_enabled {
            return false;
        }
        if !matches!(action, "initialize repository" | "trust repository")
            && self.repositories.discovered
            && self.repositories.active.is_none()
        {
            self.notify("Open a Git repository in Source Control first");
            return false;
        }
        if self.bg_git_action_running || self.bg_git_remote_running {
            self.notify("Another git operation is already running");
            return false;
        }
        self.bg_git_action_running = true;
        self.status_message = format!("Git {action}...");
        let log = self.git_output();
        let operation = self
            .remote_workspace
            .is_none()
            .then(|| log.operation("native Git", action, &root.to_string_lossy()));
        let sender = self.background.sender.clone();
        self.background.spawn(worker_name, move || {
            // Typed jobs open/validate their repository themselves. Opening
            // it here as well adds another metadata round trip on shared disks.
            if let Some(operation) = &operation {
                operation.stage("Running");
            }
            let result = job(root);
            if let Some(operation) = &operation {
                operation.result(&result, |_| "Repository operation finished".into());
            }
            // Completion must release the operation gate even after a folder
            // switch. Commit requests carry their original repository identity
            // so they cannot clear the new workspace's draft.
            let _ =
                sender.send(crate::background::BackgroundResult::GitActionDone { action, result });
        });
        true
    }

    /// Rapid navigation must not repeatedly walk the whole working tree.
    /// Saves, Git actions and explicit refresh bypass this gate; watcher bursts
    /// have their own bounded debounce.
    pub(crate) fn refresh_source_control_for_navigation(&mut self) {
        let now = std::time::Instant::now();
        let expired = self.workspace_watcher_active
            && self.remote_workspace.is_none()
            && self.source_control_repository_state
                == crate::app::SourceControlRepositoryState::Available
            && self.repositories.status_deadline_expired(now);
        if self.bg_git_status_running
            || !expired
                && self
                    .source_control_last_refresh
                    .is_some_and(|time| time.elapsed() < std::time::Duration::from_secs(2))
        {
            self.refresh_dirty_source_control_diffs();
            return;
        }
        if self.workspace_watcher_active {
            self.refresh_dirty_source_control_diffs();
            let fresh = self.source_control_repository_state
                == crate::app::SourceControlRepositoryState::Available
                && self.remote_workspace.is_none()
                && self.repositories.status_is_fresh(now);
            if fresh && !self.git_watcher_refresh.pending_for(&self.explorer.root) {
                return;
            }
            // Navigation does not invalidate remote Git state. Reuse fresh
            // snapshots; their full-read deadline still catches missed events.
            let paths = (fresh
                || self.remote_workspace.is_some()
                    && self.source_control_repository_state
                        == crate::app::SourceControlRepositoryState::Available)
                .then(Default::default);
            self.start_source_control_status_refresh(paths);
        } else {
            self.refresh_source_control_async();
        }
    }

    /// Reuse discovered roots between invalidations; one worker serializes status
    /// scans instead of competing readers walking the same disks concurrently.
    pub(crate) fn refresh_source_control_async(&mut self) {
        self.refresh_source_control_for_paths(None);
    }

    pub(crate) fn ensure_initial_source_control_status(&mut self) {
        // Restoring a Source Control panel can already have started this read.
        if !self.bg_git_status_running && self.source_control_last_refresh.is_none() {
            self.refresh_source_control_async();
        }
    }

    pub(crate) fn refresh_source_control_changed_paths(
        &mut self,
        paths: impl IntoIterator<Item = std::path::PathBuf>,
    ) {
        // These paths are authoritative for diff invalidation even when the
        // status collector needs its unwatched-workspace full-scan fallback.
        self.refresh_source_control_for_paths(Some(paths.into_iter().collect()));
    }

    pub(crate) fn refresh_source_control_for_paths(
        &mut self,
        paths: Option<rustc_hash::FxHashSet<std::path::PathBuf>>,
    ) {
        if !self.source_control_enabled || !self.has_open_folder() {
            return;
        }
        self.refresh_source_control_diffs_for_paths(paths.as_ref());
        self.start_source_control_status_refresh(paths);
    }

    pub(crate) fn start_source_control_status_refresh(
        &mut self,
        mut paths: Option<rustc_hash::FxHashSet<std::path::PathBuf>>,
    ) {
        if !self.source_control_enabled || self.defer_git_status(paths.as_ref(), false) {
            return;
        }
        let refs_changed = self.absorb_git_watcher_refresh(&mut paths);
        self.start_source_control_status_refresh_with_feedback(paths, false);
        if refs_changed {
            self.refresh_git_log_async();
            self.refresh_git_branch_async();
        }
    }

    pub(crate) fn start_source_control_status_refresh_with_feedback(
        &mut self,
        mut paths: Option<rustc_hash::FxHashSet<std::path::PathBuf>>,
        passive: bool,
    ) {
        if !self.source_control_enabled {
            return;
        }
        if self.defer_git_status(paths.as_ref(), passive) {
            return;
        }
        if self
            .repositories
            .workspace
            .as_ref()
            .is_some_and(|root| root != &self.explorer.root)
        {
            self.repositories = Default::default();
        }
        self.repositories.workspace = Some(self.explorer.root.clone());
        if self.bg_git_status_running {
            self.bg_git_status_passive &= passive;
            if self.bg_git_status_pending {
                match (&mut self.pending_git_status_paths, paths) {
                    (Some(pending), Some(paths)) => pending.extend(paths),
                    (pending, _) => *pending = None,
                }
            } else {
                self.pending_git_status_paths = paths;
            }
            self.bg_git_status_pending = true;
            return;
        }
        if self.repositories.rescan
            || !self.repositories.discovered
            || !self.workspace_watcher_active
        {
            paths = None;
        }
        self.bg_git_status_running = true;
        self.bg_git_status_passive = passive;
        let report_discovery = self.source_control_repository_state
            != crate::app::SourceControlRepositoryState::Available;
        let publish_primary = !self.repositories.discovered && self.repositories.entries.is_empty();
        let preferred = self.repositories.preferred.clone();
        let root = self.explorer.root.clone();
        let workspace_generation = self.workspace_generation;
        let known = (self.repositories.discovered
            && !self.repositories.rescan
            && self.repositories.errors.is_empty())
        .then(|| crate::git_repositories::Discovery {
            errors: Vec::new(),
            roots: self
                .repositories
                .entries
                .iter()
                .filter(|repo| Some(&repo.root) != self.repositories.parent.as_ref())
                .map(|repo| repo.root.clone())
                .collect(),
            parent: self.repositories.parent.clone(),
            workspace: self
                .repositories
                .canonical_workspace
                .clone()
                .unwrap_or_else(|| self.explorer.root.clone()),
        });
        self.repositories.rescan = false;
        let parent_open = self.repositories.parent_open;
        let repository_generation = self.repositories.membership_generation;
        let include_untracked = self.sc_visibility.untracked;
        let closed = self.repositories.closed.clone();
        let sender = self.source_control_sender();
        let log = self.git_output();
        if let Some(remote) = self.remote_workspace.clone() {
            let mut fallback = crate::git_repositories::Discovery {
                roots: self
                    .repositories
                    .entries
                    .iter()
                    .filter(|repo| Some(&repo.root) != self.repositories.parent.as_ref())
                    .map(|repo| repo.root.clone())
                    .collect(),
                parent: self.repositories.parent.clone(),
                workspace: self
                    .repositories
                    .canonical_workspace
                    .clone()
                    .unwrap_or_else(|| root.clone()),
                errors: Vec::new(),
            };
            let paths = paths.and_then(|paths| {
                paths
                    .iter()
                    .map(|path| remote.remote_path(path))
                    .collect::<Result<Vec<_>, _>>()
                    .ok()
            });
            let known = known.and_then(|known| {
                Some(crate::remote::git::Discovery {
                    errors: Vec::new(),
                    roots: known
                        .roots
                        .iter()
                        .map(|path| remote.remote_path(path))
                        .collect::<Result<_, _>>()
                        .ok()?,
                    parent: known
                        .parent
                        .as_ref()
                        .map(|path| remote.remote_path(path))
                        .transpose()
                        .ok()?,
                })
            });
            let closed = closed
                .iter()
                .filter_map(|path| remote.remote_path(path).ok())
                .collect();
            let progress = publish_primary.then(|| crate::remote::git::StatusProgressOptions {
                preferred: preferred
                    .as_ref()
                    .and_then(|path| remote.remote_path(path).ok()),
            });
            self.background
                .read_for_file("remote-git-status", &root.clone(), false, move || {
                    let result = remote.git_snapshot_progress(
                        crate::remote::git::StatusQuery {
                            include_untracked,
                            known,
                            parent_open,
                            closed,
                            changed: paths,
                            revalidate: false,
                        },
                        progress,
                        sender.cancellation(),
                        |progress| {
                            use crate::{background::BackgroundResult, remote::git::StatusUpdate};
                            let update = match progress {
                                StatusUpdate::Repository {
                                    root: repository,
                                    branch,
                                } => BackgroundResult::GitRepositoryFound {
                                    root: root.clone(),
                                    workspace_generation,
                                    repository_generation,
                                    repository,
                                    branch,
                                },
                                StatusUpdate::Snapshot { discovery, scan } => {
                                    fallback = discovery.clone();
                                    BackgroundResult::GitRepositories {
                                        root: root.clone(),
                                        workspace_generation,
                                        repository_generation,
                                        complete: false,
                                        include_untracked,
                                        discovery,
                                        scans: vec![*scan],
                                    }
                                }
                            };
                            sender
                                .send(update)
                                .map_err(|_| std::io::Error::from(std::io::ErrorKind::Interrupted))
                        },
                    );
                    match result {
                        Ok((discovery, scans)) => {
                            let _ =
                                sender.send(crate::background::BackgroundResult::GitRepositories {
                                    root,
                                    workspace_generation,
                                    repository_generation,
                                    complete: true,
                                    include_untracked,
                                    discovery,
                                    scans,
                                });
                        }
                        Err(error) => {
                            let mut discovery = fallback;
                            discovery.errors.push(crate::git_trust::Failure {
                                root: root.clone(),
                                message: error.to_string(),
                                kind: crate::git_trust::FailureKind::Workspace,
                            });
                            let _ =
                                sender.send(crate::background::BackgroundResult::GitRepositories {
                                    root,
                                    workspace_generation,
                                    repository_generation,
                                    complete: true,
                                    include_untracked,
                                    discovery,
                                    scans: Vec::new(),
                                });
                        }
                    }
                });
            return;
        }
        self.background.spawn("git-status", move || {
            use crate::{background::BackgroundResult, git_repositories::{Discovery, Scan}};

            if sender.is_cancelled() { return; }
            let operation = crate::git_output::native(&log, "Refresh status", &root);
            let announce = |repository: &Path, branch: String| {
                if report_discovery {
                    let _ = sender.send(BackgroundResult::GitRepositoryFound {
                        root: root.clone(), workspace_generation, repository_generation,
                        repository: repository.to_owned(),
                        branch,
                    });
                }
            };
            let send_update = |discovery, scans, complete| {
                sender.send(BackgroundResult::GitRepositories {
                    root: root.clone(), workspace_generation, repository_generation,
                    complete, include_untracked, discovery, scans,
                })
            };
            let mut announced = false;
            let mut published = None;
            let mut primary_error = None;
            let mut discovery = if let Some(known) = known {
                if report_discovery { refresh::recheck_workspace_repository(known, &root, parent_open) }
                else { known }
            } else {
                operation.stage("Discovering Git repositories");
                crate::git_repositories::discover_reporting(&root, sender.cancellation(), |workspace, repository, repo| {
                    if closed.contains(repository) || (!repository.starts_with(workspace) && !parent_open)
                        || preferred.as_deref().is_some_and(|preferred| preferred != repository)
                    {
                        return;
                    }
                    if !announced {
                        announce(repository, crate::git_repositories::branch_name(repo).unwrap_or_default());
                        announced = true;
                    }
                    if !publish_primary || published.is_some()
                        || (repository != workspace && preferred.as_deref() != Some(repository))
                    { return; }

                    // The restored selection (or workspace repository)
                    // need not wait for the remaining nested project search.
                    operation.stage("Scanning initial repository");
                    let snapshot = read_source_control_status(repo, repository, sender.cancellation(),
                        |path| path.to_string_lossy().into_owned(), &mut None, include_untracked, false);
                    if let Some(error) = snapshot.error {
                        primary_error = Some(error);
                    } else if !sender.is_cancelled() && snapshot.workdir.as_deref() == Some(repository) {
                        let scan = Scan {
                            root: repository.to_owned(), files: snapshot.files, branch: snapshot.branch,
                            operation: snapshot.operation, worktree_paths: None, include_untracked,
                        };
                        let count = scan.files.len();
                        let primary = Discovery {
                            workspace: workspace.to_owned(),
                            roots: if repository.starts_with(workspace) { vec![scan.root.clone()] } else { Vec::new() },
                            parent: (!repository.starts_with(workspace)).then(|| scan.root.clone()), errors: Vec::new(),
                        };
                        if send_update(primary, vec![scan], false).is_ok() {
                            published = Some((repository.to_owned(), count));
                        }
                    }
                    operation.stage("Discovering nested repositories");
                })
            };
            if let Some(error) = primary_error { discovery.errors.push(error); }
            let mut roots = discovery.roots.clone();
            if parent_open && let Some(parent) = &discovery.parent { roots.push(parent.clone()); }
            roots.retain(|root| !closed.contains(root));
            if !announced
                && let Some(repository) = preferred.as_ref()
                    .filter(|repository| roots.contains(repository))
                    .or_else(|| roots.first())
            {
                let branch = git2::Repository::open(repository).ok()
                    .and_then(|repo| crate::git_repositories::branch_name(&repo).ok()).unwrap_or_default();
                announce(repository, branch);
            }
            if let Some((root, _)) = &published { roots.retain(|path| path != root); }
            if !roots.is_empty() { operation.stage("Scanning Git changes"); }
            let scans = refresh::collect(&mut discovery, roots, paths, &root, sender.cancellation(), include_untracked);
            if !sender.is_cancelled() {
                let result = if discovery.errors.is_empty() {
                    let snapshot_count = scans.len() + usize::from(published.is_some());
                    let status_count = scans.iter().map(|scan| scan.files.len()).sum::<usize>()
                        + published.map_or(0, |(_, count)| count);
                    Ok(format!("{} repositories found; {} snapshots updated; {} status entries; untracked={include_untracked}",
                        discovery.roots.len(), snapshot_count, status_count))
                } else {
                    Err(discovery.errors.iter().map(|error| error.message.as_str()).collect::<Vec<_>>().join("\n"))
                };
                operation.result(&result, Clone::clone);
            }
            let _ = send_update(discovery, scans, true);
        });
    }

    pub(crate) fn git_initialize_repository(&mut self) {
        if self.source_control_repository_state != crate::app::SourceControlRepositoryState::Missing
        {
            return;
        }
        self.queue_git_task(
            "git-init",
            "initialize repository",
            crate::git_tasks::Task::Init,
        );
    }

    #[cfg(test)]
    pub(crate) fn git_stage_file(&mut self, idx: usize) {
        let changes = self
            .source_control_files
            .get(idx)
            .cloned()
            .into_iter()
            .collect();
        self.git_stage_changes(changes);
    }

    pub(crate) fn git_stage_changes(&mut self, changes: Vec<GitFileChange>) {
        let changes: Vec<_> = changes
            .into_iter()
            .filter(|change| !change.staged)
            .collect();
        if changes.is_empty() {
            return;
        }
        self.queue_git_task("git-stage", "stage", crate::git_tasks::Task::Stage(changes));
    }

    #[cfg(test)]
    pub(crate) fn git_unstage_file(&mut self, idx: usize) {
        let changes = self
            .source_control_files
            .get(idx)
            .cloned()
            .into_iter()
            .collect();
        self.git_unstage_changes(changes);
    }

    pub(crate) fn git_unstage_changes(&mut self, changes: Vec<GitFileChange>) {
        let changes: Vec<_> = changes.into_iter().filter(|change| change.staged).collect();
        if changes.is_empty() {
            return;
        }
        self.queue_git_task(
            "git-unstage",
            "unstage",
            crate::git_tasks::Task::Unstage(changes),
        );
    }

    pub(crate) fn git_stage_all(&mut self) {
        self.queue_git_task(
            "git-stage-all",
            "stage all",
            crate::git_tasks::Task::StageAll,
        );
    }

    pub(crate) fn git_unstage_all(&mut self) {
        self.queue_git_task(
            "git-unstage-all",
            "unstage all",
            crate::git_tasks::Task::UnstageAll,
        );
    }

    pub(crate) fn git_stage_hunk(&mut self, file: &Path, line: usize) {
        if self.remote_workspace.is_some() {
            self.remote_hunk_action(file, line, crate::remote::hunk::Kind::Stage);
            return;
        }
        self.queue_index_hunk_action(file, line, false);
    }

    pub(crate) fn git_unstage_hunk(&mut self, file: &Path, line: usize) {
        if self.remote_workspace.is_some() {
            self.remote_hunk_action(file, line, crate::remote::hunk::Kind::Unstage);
            return;
        }
        self.queue_index_hunk_action(file, line, true);
    }

    /// Staging and unstaging a hunk change only the index, never the editor
    /// text, so `git diff` + `git apply` run on a worker like remote hunk
    /// actions. Two Git processes on the UI thread froze input and painting
    /// for every hunk (tens of milliseconds each on Windows).
    fn queue_index_hunk_action(&mut self, file: &Path, line: usize, unstage: bool) {
        let action = if unstage {
            "unstage hunk"
        } else {
            "stage hunk"
        };
        if let Err(err) = self.ensure_hunk_editor_ready(file, false) {
            crate::git_output::native(&self.git_output(), action, file).failed(&err);
            self.notify_error(err);
            return;
        }
        let preview = self
            .hunk_peek
            .as_ref()
            .filter(|_| self.hunk_popup_active && self.hunk_popup_file.as_deref() == Some(file))
            .map(|peek| {
                (
                    peek.source.header.clone(),
                    peek.source.hunks[peek.selected].clone(),
                )
            });
        let hint = self.repository_hint_for_path(file);
        let label = Self::git_hunk_label(file);
        let file = file.to_path_buf();
        self.run_git_action_async(
            if unstage {
                "git-unstage-hunk"
            } else {
                "git-stage-hunk"
            },
            action,
            move |_| {
                let (repo, rel_path) = Self::hunk_repository(&file, hint.as_deref())?;
                if !Self::git_file_is_trackable(&repo, &rel_path) {
                    return Err("Hunk actions are unavailable for untracked files".into());
                }
                let repo_root = repo.workdir().expect("hunk repository has a worktree");
                let patch_text = Self::git_diff_patch_text_at(repo_root, &rel_path, unstage)?;
                let patch = parse_git_file_patch(&patch_text).ok_or_else(|| {
                    format!(
                        "No {} hunks found in {}",
                        if unstage { "staged" } else { "unstaged" },
                        file.display()
                    )
                })?;
                let selected = if let Some((header, expected)) = preview {
                    Self::validated_preview_patch(&patch, &header, &expected)?
                } else if unstage {
                    let (index_text, worktree_text) =
                        read_index_and_worktree_text_at(&repo, &rel_path, &file)?;
                    let worktree_line_number = line.saturating_add(1);
                    let mapped_line_number =
                        map_worktree_line_to_index_line(&index_text, &worktree_text, line)
                            .map(|mapped| mapped.saturating_add(1))
                            .unwrap_or(worktree_line_number);
                    select_patch_hunk(&patch, mapped_line_number, true)
                        .or_else(|| select_patch_hunk(&patch, worktree_line_number, true))
                        .ok_or_else(|| {
                            format!("No staged hunk found at line {worktree_line_number}")
                        })?
                } else {
                    let line_number = line.saturating_add(1);
                    select_patch_hunk(&patch, line_number, true)
                        .ok_or_else(|| format!("No unstaged hunk found at line {line_number}"))?
                };
                let mut args = vec!["apply".to_string(), "--cached".to_string()];
                if unstage {
                    args.push("--reverse".to_string());
                }
                args.extend([
                    "--whitespace=nowarn".to_string(),
                    "--unidiff-zero".to_string(),
                ]);
                Self::run_git_apply(repo_root, &args, &selected)?;
                Ok(crate::background::GitActionOutcome {
                    message: format!(
                        "{} hunk in {label}",
                        if unstage { "Reverted" } else { "Staged" }
                    ),
                    refresh_line_status: true,
                    ..Default::default()
                })
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn wait_for_git_action(&mut self) {
        self.wait_for_background(std::time::Duration::from_secs(20), |app| {
            !app.bg_git_action_running
        });
    }

    pub(crate) fn git_discard_hunk(&mut self, file: &Path, line: usize) {
        if self.remote_workspace.is_some() {
            self.remote_hunk_action(file, line, crate::remote::hunk::Kind::Discard);
            return;
        }
        let operation = crate::git_output::native(
            &self.git_output(),
            "git apply --reverse (discard hunk)",
            file,
        );
        let label = Self::git_hunk_label(file);
        if let Err(err) = self.ensure_hunk_actions_ready(file, true) {
            operation.failed(&err);
            self.notify_error(err);
            return;
        }
        let result =
            self.selected_unstaged_hunk_patch(file, line)
                .and_then(|(repo_root, patch)| {
                    Self::run_git_apply(
                        &repo_root,
                        &[
                            "apply".to_string(),
                            "--reverse".to_string(),
                            "--whitespace=nowarn".to_string(),
                            "--unidiff-zero".to_string(),
                        ],
                        &patch,
                    )
                });
        operation.result(&result, |_| "Hunk discarded".into());
        let discarded = result.is_ok();
        match result {
            Ok(()) => {
                // Install the result and its undo step before another input
                // can use the old text/line numbers or undo a previous edit.
                let reload = self.reload_clean_editor_from_disk(file);
                self.refresh_source_control_async();
                self.refresh_git_line_status_async();
                match reload {
                    Ok(()) => {}
                    Err(err) => {
                        self.queue_file_reload(file.to_path_buf());
                        self.notify_error(format!(
                            "Discarded hunk in {label}, but could not reload it: {err}"
                        ));
                    }
                }
            }
            Err(err) => self.notify_error(format!("Discard hunk failed: {err}")),
        }
        self.finish_hunk_preview_action("discard hunk", discarded);
    }

    pub(crate) fn git_discard_changes(&mut self, mut changes: Vec<GitFileChange>) {
        // A file can be selected in both sections. Discard it once, with the
        // staged selection explicitly authorizing restoration to HEAD.
        changes.sort_by(|a, b| a.path.cmp(&b.path).then(b.staged.cmp(&a.staged)));
        changes.dedup_by(|a, b| a.path == b.path);
        if changes.is_empty() {
            return;
        }
        self.queue_git_task(
            "git-discard",
            "discard",
            crate::git_tasks::Task::Discard(changes),
        );
    }

    pub(crate) fn open_source_control_entry(&mut self, change: &GitFileChange) {
        let path = self.workspace_file_path(&self.source_control_root().join(&change.path));
        if change.directory {
            if crate::native_paths::strip_prefix(&path, &self.explorer.root).is_none() {
                self.notify("Directory is outside the current Explorer root");
                return;
            }
            self.show_explorer = true;
            self.sidebar_view = crate::app::SidebarView::Explorer;
            self.active_pane = crate::app::ActivePane::Explorer;
            if self.explorer.reveal_file_deferred(&path) {
                self.refresh_explorer_tree_async();
            }
        } else {
            self.open_file(&path);
        }
    }

    pub(crate) fn open_source_control_diff(&mut self, idx: usize) {
        self.open_source_control_change(idx, false);
    }

    pub(crate) fn open_source_control_change(&mut self, idx: usize, keep_open: bool) {
        let change = match self.source_control_view_files().get(idx) {
            Some(c) => c.clone(),
            None => return,
        };
        let file_path = self.workspace_file_path(&self.source_control_root().join(&change.path));
        if change.directory {
            self.open_source_control_entry(&change);
            return;
        }
        if change.is_unmerged() {
            self.open_file(&file_path);
            self.active_pane = crate::app::ActivePane::Editor;
            return;
        }
        let repository = self.source_control_root().to_owned();
        let deleted = change.status == 'D';
        let review = if self.reviewing_source_control() && self.enable_preview_tabs {
            self.open_review_diff(&file_path, deleted, change.staged, &repository)
        } else {
            None
        };
        let opened = review.or_else(|| {
            self.with_source_control_preview(|app, slot| {
                app.open_source_control_preview_diff(
                    &file_path,
                    deleted,
                    change.staged,
                    &repository,
                    slot,
                )
            })
            .or_else(|| {
                self.open_source_control_diff_in_repository(
                    &file_path,
                    deleted,
                    change.staged,
                    Some(repository),
                );
                self.tabs.get(self.active_tab).map(|tab| tab.kind)
            })
        });
        if keep_open
            && let Some(kind @ crate::app::TabKind::Diff(_)) = opened
            && let Some((group, index)) = self.tab_kind_location(kind)
        {
            self.keep_preview_tab_open(group, index);
        }
    }

    /// Request the active Source Control comparison (or HEAD for a regular editor)
    /// without reading blobs, flattening ropes,
    /// or running the diff algorithm on the terminal event loop.
    pub(crate) fn request_compare_with_git_async(&mut self) -> bool {
        if !self.source_control_enabled {
            return false;
        }
        let Some(editor) = self.editor() else {
            return false;
        };
        if editor.encoding == "Binary" {
            self.reject_binary_diff();
            return false;
        }
        let Some(file_path) = editor.file_path.clone() else {
            return false;
        };
        let file_name = editor.file_display_name().into_owned();
        let still_loading = editor.bg_loading;
        if editor.large_file_mode {
            self.notify(
                "Diff is paused for this large file; adjust the large-file threshold to enable it",
            );
            return false;
        }

        self.clear_diff_state();
        self.git_compare_generation = self.git_compare_generation.wrapping_add(1);
        self.pending_git_compare_path = Some(file_path.clone());
        self.bg_git_compare_running = false;
        self.status_message = if still_loading {
            format!("Loading file for diff: {file_name}...")
        } else {
            format!("Preparing diff: {file_name}...")
        };
        self.start_pending_git_compare_for_path(&file_path);
        true
    }

    /// Start a pending compare once the target editor has real file contents.
    /// `FileLoaded` calls this again after replacing its placeholder rope.
    pub(crate) fn start_pending_git_compare_for_path(&mut self, file_path: &Path) {
        if !self.source_control_enabled {
            return;
        }
        if self.bg_git_compare_running
            || self.pending_git_compare_path.as_deref() != Some(file_path)
        {
            return;
        }
        if !self.workspace_visible {
            return;
        }

        let Some(editor) = self.editor() else {
            return;
        };
        if editor.bg_loading || editor.file_path.as_deref() != Some(file_path) {
            return;
        }
        if editor.large_file_mode {
            self.clear_diff_state();
            self.notify(
                "Diff is paused for this large file; adjust the large-file threshold to enable it",
            );
            return;
        }
        if editor.encoding == "Binary" {
            self.reject_binary_diff();
            return;
        }

        let target = crate::background::GitCompareTarget {
            generation: self.git_compare_generation,
            file_path: file_path.to_path_buf(),
            content_version: editor.content_version,
            len_bytes: editor.rope.len_bytes(),
            line_count: editor.rope.len_lines(),
            last_disk_modified: editor.last_disk_modified,
        };
        let target_rope = editor.rope.clone();
        let algorithm = self.diff_algorithm;
        let staged = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| self.diff_tabs.staged_for_tab(tab));
        let file_name = editor.file_display_name().into_owned();
        let hint = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| self.diff_tabs.repository_for_tab(tab))
            .map(Path::to_owned)
            .or_else(|| self.repository_hint_for_path(&target.file_path));
        let sender = self.source_control_sender();
        self.bg_git_compare_running = true;
        self.status_message = format!("Preparing diff: {file_name}...");
        if let Some(remote) = self.remote_workspace.clone() {
            self.background.spawn("remote-git-compare", move || {
                let result = (|| -> Result<crate::background::PreparedGitCompare, String> {
                    let (base, target_snapshot, source_revisions) = if let Some(staged) = staged {
                        let sources = remote
                            .git_diff_sources(
                                &target.file_path,
                                hint.as_deref(),
                                staged,
                                None,
                                sender.cancellation(),
                            )
                            .map_err(|error| error.to_string())?;
                        let snapshot =
                            staged.then(|| ropey::Rope::from_str(sources.index_content()));
                        (sources.base, snapshot, Some(sources.revisions))
                    } else {
                        let sources = remote
                            .git_sources(&target.file_path, hint.as_deref(), false)
                            .map_err(|error| error.to_string())?;
                        (sources.head.clone(), None, None)
                    };
                    if sender.is_cancelled() {
                        return Err("Git comparison cancelled".into());
                    }
                    let is_new_file = staged.is_some() && base.is_none();
                    let base_content = base.unwrap_or_default();
                    let comparison_target = target_snapshot.as_ref().unwrap_or(&target_rope);
                    let crate::background::PreparedDiffRefresh {
                        base_content,
                        diff_lines,
                        render_cache,
                        target_line_markers,
                    } = crate::background::PreparedDiffRefresh::new(
                        base_content,
                        &comparison_target.to_string(),
                        comparison_target.len_lines(),
                        algorithm,
                    );
                    Ok(crate::background::PreparedGitCompare {
                        source_revisions,
                        target_snapshot,
                        is_new_file,
                        base_content,
                        file_name,
                        diff_lines,
                        render_cache,
                        target_line_markers,
                    })
                })();
                let _ =
                    sender.send(crate::background::BackgroundResult::GitCompare { target, result });
            });
            return;
        }

        self.background.spawn("git-compare", move || {
            if sender.is_cancelled() {
                return;
            }
            let result = (|| -> Result<crate::background::PreparedGitCompare, String> {
                let repo = crate::git_repositories::open_file_repository(
                    &target.file_path,
                    hint.as_deref(),
                )
                .map_err(|error| format!("Git repository not found: {error}"))?;
                if sender.is_cancelled() {
                    return Err("Git comparison cancelled".into());
                }
                let workdir = repo
                    .workdir()
                    .ok_or_else(|| "Bare repositories are not supported".to_string())?;
                let relative =
                    repository_relative_path(workdir, &target.file_path).ok_or_else(|| {
                        format!(
                            "{} is not inside the repository worktree",
                            target.file_path.display()
                        )
                    })?;
                let (base_content, target_snapshot, source_revisions) = if let Some(staged) = staged
                {
                    let sources = crate::git_diff_sources::read(&repo, &relative, staged, None)?;
                    let snapshot = staged.then(|| ropey::Rope::from_str(sources.index_content()));
                    (sources.base, snapshot, Some(sources.revisions))
                } else {
                    (head_file_content(&repo, &relative, false)?, None, None)
                };
                let is_new_file = staged.is_some() && base_content.is_none();
                let base_content = base_content.unwrap_or_default();
                let comparison_target = target_snapshot.as_ref().unwrap_or(&target_rope);
                if sender.is_cancelled() {
                    return Err("Git comparison cancelled".into());
                }
                let crate::background::PreparedDiffRefresh {
                    base_content,
                    diff_lines,
                    render_cache,
                    target_line_markers,
                } = crate::background::PreparedDiffRefresh::new(
                    base_content,
                    &comparison_target.to_string(),
                    comparison_target.len_lines(),
                    algorithm,
                );
                let file_name = relative
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| target.file_path.display().to_string());

                Ok(crate::background::PreparedGitCompare {
                    source_revisions,
                    target_snapshot,
                    is_new_file,
                    base_content,
                    file_name,
                    diff_lines,
                    render_cache,
                    target_line_markers,
                })
            })();

            // Error OK: receiver dropped means the application has exited.
            let _ = sender.send(crate::background::BackgroundResult::GitCompare { target, result });
        });
    }

    pub(crate) fn git_commit(&mut self) {
        if self.current_git_operation().is_some() {
            self.continue_git_operation();
            return;
        }
        if !self.source_control_enabled {
            return;
        }
        if self.bg_git_action_running || self.bg_git_remote_running {
            self.notify("Another git operation is already running");
            return;
        }
        if self.source_control_commit_msg.trim().is_empty() {
            self.notify("Commit message cannot be empty");
            return;
        }
        if !self.source_control_files.iter().any(|f| f.staged) {
            self.sc_stage_all_commit_request = Some(GitCommitRequest {
                root: self.source_control_root().to_owned(),
                message: self.source_control_commit_msg.clone(),
            });
            self.modal = crate::ui_modal::ModalState::default();
            return;
        }
        let message = self.source_control_commit_msg.clone();
        self.queue_git_task(
            "git-commit",
            "commit",
            crate::git_tasks::Task::Commit {
                message,
                stage_all: false,
            },
        );
    }

    pub(crate) fn confirm_stage_all_commit(&mut self) {
        let Some(request) = self.sc_stage_all_commit_request.take() else {
            return;
        };
        if !self.current_repository_matches(&request.root) {
            self.notify("Workspace changed; please try Commit again");
            return;
        }
        self.queue_git_task(
            "git-stage-and-commit",
            "stage and commit",
            crate::git_tasks::Task::Commit {
                message: request.message,
                stage_all: true,
            },
        );
    }

    /// Auto-save the current file if OnFocusChange mode is active.
    /// Call this before switching away from the current tab.
    pub(crate) fn auto_save_on_focus_change(&mut self) {
        if !matches!(self.auto_save, AutoSaveMode::OnFocusChange) {
            return;
        }
        self.queue_auto_save_for_modified_tabs();
    }

    /// Auto-save when the terminal window loses focus. OnFocusChange also applies
    /// because the active editor necessarily loses focus with its window.
    pub(crate) fn auto_save_on_window_change(&mut self) {
        if !matches!(
            self.auto_save,
            AutoSaveMode::OnFocusChange | AutoSaveMode::OnWindowChange
        ) {
            return;
        }
        self.queue_auto_save_for_modified_tabs();
    }

    fn queue_auto_save_for_modified_tabs(&mut self) {
        if self.workspaces.exit.is_some()
            || self.workspace_set_preserving()
            || self.exit_keep_unsaved_quit
            || self.exit_discard_quit
            || self.shutdown_anim_active
        {
            return;
        }
        let trim = self.trim_trailing_on_save;
        let newline = self.insert_final_newline;
        let paste_document = self.pending_paste_document();
        let mut bg_jobs: Vec<crate::editor::BackgroundSaveRequest> = Vec::new();
        for tab in &self.tabs {
            if tab.editor.modified
                && tab.editor.file_path.is_some()
                && paste_document != Some(tab.editor.save_identity)
            {
                // Always use background save to avoid blocking UI on focus change
                if let Some(job) = tab.editor.background_save_request(trim, newline, false) {
                    bg_jobs.push(job);
                }
            }
        }
        for group in &self.groups {
            for tab in &group.tabs {
                if tab.editor.modified
                    && tab.editor.file_path.is_some()
                    && paste_document != Some(tab.editor.save_identity)
                {
                    if let Some(job) = tab.editor.background_save_request(trim, newline, false) {
                        bg_jobs.push(job);
                    }
                }
            }
        }
        for job in bg_jobs {
            self.queue_background_save_job(job);
        }
    }

    pub(crate) fn find_editor_mut_by_path(
        &mut self,
        path: &Path,
    ) -> Option<&mut crate::editor::Editor> {
        let active_matches = self
            .tabs
            .get(self.active_tab)
            .filter(|tab| tab.kind == crate::app::TabKind::File)
            .and_then(|tab| tab.editor.file_path.as_deref())
            .is_some_and(|other| Self::same_open_path(other, path));
        if active_matches {
            return self.editor_mut();
        }

        if let Some(tab) = self.tabs.iter_mut().find(|tab| {
            tab.kind == crate::app::TabKind::File
                && tab
                    .editor
                    .file_path
                    .as_deref()
                    .is_some_and(|other| Self::same_open_path(other, path))
        }) {
            tab.editor.refresh_document();
            return Some(&mut tab.editor);
        }

        for group in &mut self.groups {
            if let Some(tab) = group.tabs.iter_mut().find(|tab| {
                tab.kind == crate::app::TabKind::File
                    && tab
                        .editor
                        .file_path
                        .as_deref()
                        .is_some_and(|other| Self::same_open_path(other, path))
            }) {
                tab.editor.refresh_document();
                return Some(&mut tab.editor);
            }
        }

        None
    }

    fn reload_clean_editor_from_disk(&mut self, path: &Path) -> Result<(), String> {
        let matches = |tab: &crate::app::Tab| {
            tab.kind == crate::app::TabKind::File
                && tab.editor.file_path.as_deref() == Some(path)
                && !tab.editor.modified
                && !tab.editor.bg_loading
        };
        if !self
            .tabs
            .iter()
            .chain(self.groups.iter().flat_map(|group| &group.tabs))
            .any(matches)
        {
            return Ok(());
        }
        // Read once and share the Rope across all open copies. A queued
        // watcher read may predate the discard, so retire that result too.
        let loaded = crate::editor::load_text_file(path).map_err(|error| error.to_string())?;
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
        {
            if matches(tab) {
                tab.editor.apply_reloaded_file(loaded.clone());
            }
        }
        self.refresh_pending_file_reload(path.to_path_buf());
        Ok(())
    }

    pub(crate) fn ensure_hunk_actions_ready(
        &mut self,
        file: &Path,
        discard: bool,
    ) -> Result<(), String> {
        self.ensure_hunk_editor_ready(file, discard)?;
        if self.remote_workspace.is_none() {
            let hint = self.repository_hint_for_path(file);
            let (repo, path) = Self::hunk_repository(file, hint.as_deref())?;
            if !Self::git_file_is_trackable(&repo, &path) {
                return Err("Hunk actions are unavailable for untracked files".into());
            }
        }
        Ok(())
    }

    fn ensure_hunk_editor_ready(&self, file: &Path, discard: bool) -> Result<(), String> {
        if !self.source_control_enabled {
            return Err("Source Control is disabled".into());
        }
        if self.bg_git_action_running || self.bg_git_remote_running {
            return Err("Another git operation is already running".into());
        }
        if self.pending_file_saves.contains_key(file)
            || self.deferred_file_saves.contains_key(file)
            || self
                .pending_save_as
                .values()
                .any(|(_, target)| Self::paths_may_share_entry(target, file))
            || self.chat.rollback.file_busy(file)
        {
            return Err(
                "Wait for the file operation to finish before using git hunk actions".into(),
            );
        }
        if self.should_render_diff_for_active_editor()
            && self
                .editor()
                .and_then(|editor| editor.file_path.as_deref())
                .is_some_and(|other| Self::paths_may_share_entry(other, file))
        {
            return Err("Hunk actions are unavailable in compare view".to_string());
        }
        for tab in self
            .tabs
            .iter()
            .chain(self.groups.iter().flat_map(|group| &group.tabs))
            .filter(|tab| {
                tab.kind == crate::app::TabKind::File
                    && tab
                        .editor
                        .file_path
                        .as_deref()
                        .is_some_and(|other| Self::paths_may_share_entry(other, file))
            })
        {
            let editor = &tab.editor;
            if editor.modified {
                return Err("Save the file before using git hunk actions".to_string());
            }
            if editor.bg_loading {
                return Err(
                    "Wait for the file to finish loading before using git hunk actions".into(),
                );
            }
            if discard && editor.read_only {
                return Err("Cannot discard a hunk while the file is read-only".into());
            }
        }
        Ok(())
    }

    fn git_hunk_label(file: &Path) -> String {
        file.file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| file.display().to_string())
    }

    fn git_repo_root_and_rel_path(
        &mut self,
        file: &Path,
    ) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
        let hint = self.repository_hint_for_path(file);
        let (repo, path) = Self::hunk_repository(file, hint.as_deref())?;
        Ok((
            repo.workdir()
                .expect("hunk repository has a worktree")
                .to_owned(),
            path,
        ))
    }

    fn hunk_repository(
        file: &Path,
        hint: Option<&Path>,
    ) -> Result<(git2::Repository, PathBuf), String> {
        let repo = crate::git_repositories::open_file_repository(file, hint)?;
        let workdir = repo
            .workdir()
            .ok_or_else(|| "Bare repositories are not supported".to_string())?;
        let rel_path = repository_relative_path(workdir, file)
            .ok_or_else(|| format!("{} is not inside the repository worktree", file.display()))?;
        Ok((repo, rel_path))
    }

    fn git_file_is_trackable(repo: &git2::Repository, path: &Path) -> bool {
        repo.index()
            .is_ok_and(|index| index.get_path(path, 0).is_some())
            || repo
                .head()
                .and_then(|head| head.peel_to_tree())
                .is_ok_and(|tree| tree.get_path(path).is_ok())
    }

    pub(crate) fn run_git_capture(repo_root: &Path, args: &[String]) -> Result<String, String> {
        let output = crate::git_repositories::git_command(repo_root)?
            .args(args)
            .output()
            .map_err(|err| format!("Failed to run git: {err}"))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Err(if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                "git command failed".to_string()
            })
        }
    }

    pub(crate) fn run_git_apply(
        repo_root: &Path,
        args: &[String],
        patch: &str,
    ) -> Result<(), String> {
        let mut child = crate::git_repositories::git_command(repo_root)?
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| format!("Failed to run git apply: {err}"))?;
        let write_result = if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(patch.as_bytes())
                .map_err(|err| format!("Failed to write git patch: {err}"))
        } else {
            Ok(())
        };
        let output = child
            .wait_with_output()
            .map_err(|err| format!("Failed to wait for git apply: {err}"))?;
        write_result?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Err(if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                "git apply failed".to_string()
            })
        }
    }

    fn git_diff_patch_text(
        &mut self,
        file: &Path,
        cached: bool,
    ) -> Result<(std::path::PathBuf, String), String> {
        let (repo_root, rel_path) = self.git_repo_root_and_rel_path(file)?;
        let patch = Self::git_diff_patch_text_at(&repo_root, &rel_path, cached)?;
        Ok((repo_root, patch))
    }

    fn git_diff_patch_text_at(
        repo_root: &Path,
        rel_path: &Path,
        cached: bool,
    ) -> Result<String, String> {
        let rel_arg = rel_path.to_string_lossy().replace('\\', "/");
        let mut args = vec![
            "--literal-pathspecs".to_string(),
            "diff".to_string(),
            "--no-ext-diff".to_string(),
            "--no-textconv".to_string(),
            "--no-color".to_string(),
            "--src-prefix=a/".to_string(),
            "--dst-prefix=b/".to_string(),
            "--inter-hunk-context=0".to_string(),
            "--unified=0".to_string(),
        ];
        if cached {
            args.push("--cached".to_string());
        }
        args.push("--".to_string());
        args.push(rel_arg);
        Self::run_git_capture(repo_root, &args)
    }

    /// Restore only the previewed saved-buffer hunk. Snapshot identity makes
    /// validation constant-time, and the edit copies only the restored lines:
    /// no disk/index writes, Git process, or second whole-document diff.
    pub(crate) fn revert_unsaved_hunk(&mut self) -> Result<(), String> {
        let stale = "The document changed since this preview. Reopen the hunk and try again.";
        let peek = self
            .hunk_peek
            .as_ref()
            .filter(|_| self.hunk_popup_active && self.hunk_popup_status == 'N')
            .ok_or("No unsaved change selected")?;
        let snapshot = peek.unsaved.as_ref().ok_or(stale)?;
        let hunk = peek.source.hunks.get(peek.selected).ok_or(stale)?;
        let editor = self.editor().ok_or(stale)?;
        if editor.navigation_id != snapshot.document
            || editor.file_path != self.hunk_popup_file
            || editor.content_version != snapshot.version
            || !editor.rope.is_instance(&snapshot.current)
            || !editor
                .saved_rope
                .as_ref()
                .is_some_and(|saved| saved.is_instance(&snapshot.saved))
        {
            return Err(stale.into());
        }
        if editor.read_only || editor.bg_loading {
            return Err(
                "The document is read-only or still loading; the hunk was not reverted.".into(),
            );
        }
        let range = |rope: &ropey::Rope, start: usize, count: usize| {
            // Zero-line hunks refer to an insertion boundary, not the line
            // before it. Rope ranges also retain CRLF and missing final LF.
            let start = if count == 0 {
                start
            } else {
                start.saturating_sub(1)
            };
            let end = start.checked_add(count).ok_or(stale)?;
            Ok::<_, &str>(
                rope.try_line_to_char(start).map_err(|_| stale)?
                    ..rope.try_line_to_char(end).map_err(|_| stale)?,
            )
        };
        let original = range(&snapshot.saved, hunk.old_start, hunk.old_count)?;
        let current = range(&snapshot.current, hunk.new_start, hunk.new_count)?;
        let replacement = snapshot.saved.slice(original).to_string();
        let inserted = replacement.chars().count();
        let previous_lines = editor.line_count();
        let dirty_from = editor.rope.char_to_line(current.start);
        let dirty_through = editor.rope.char_to_line(current.end);
        let offset = |(line, col): (usize, usize)| {
            let line = line.min(editor.line_count() - 1);
            let offset = editor.rope.line_to_char(line) + col.min(editor.line_len(line));
            if offset <= current.start {
                offset
            } else if offset < current.end {
                current.start
            } else {
                current.start + inserted + (offset - current.end)
            }
        };
        let cursor = offset((editor.cursor_line, editor.cursor_col));
        let extra: Vec<_> = editor.extra_cursors.iter().copied().map(offset).collect();
        let editor = self.editor_mut().ok_or(stale)?;
        editor.save_undo_public();
        editor.mark_syntax_dirty_range(dirty_from, dirty_through);
        editor.clear_selection();
        editor.snippet_cancel();
        editor.extra_cursor_anchors.clear();
        editor.desired_col = None;
        editor.rope.remove(current.clone());
        editor.rope.insert(current.start, &replacement);
        if editor.line_count() != previous_lines {
            editor.clear_stale_folds();
        }
        editor.modified = true;
        editor.mark_syntax_dirty_range(
            dirty_from,
            dirty_through.max(editor.rope.char_to_line(current.start + inserted)),
        );
        // Reverting the last change is clean without advancing the disk
        // checkpoint; pending encoding changes still require saving.
        editor.refresh_modified_from_saved();
        let position = |offset| {
            let line = editor.rope.char_to_line(offset);
            (line, offset - editor.rope.line_to_char(line))
        };
        (editor.cursor_line, editor.cursor_col) = position(cursor);
        editor.extra_cursors = extra.into_iter().map(position).collect();
        editor.clamp_cursor();
        editor.ensure_visible();
        self.sync_duplicate_file_tabs();
        Ok(())
    }

    fn selected_unstaged_hunk_patch(
        &mut self,
        file: &Path,
        line: usize,
    ) -> Result<(std::path::PathBuf, String), String> {
        let (repo_root, patch_text) = self.git_diff_patch_text(file, false)?;
        let patch = parse_git_file_patch(&patch_text)
            .ok_or_else(|| format!("No unstaged hunks found in {}", file.display()))?;
        if let Some(selected) = self.previewed_hunk_patch(file, &patch)? {
            return Ok((repo_root, selected));
        }
        let line_number = line.saturating_add(1);
        let selected = select_patch_hunk(&patch, line_number, true)
            .ok_or_else(|| format!("No unstaged hunk found at line {line_number}"))?;
        Ok((repo_root, selected))
    }

    fn previewed_hunk_patch(
        &self,
        file: &Path,
        patch: &crate::app_git_display::GitFilePatch,
    ) -> Result<Option<String>, String> {
        let Some(peek) = self
            .hunk_peek
            .as_ref()
            .filter(|_| self.hunk_popup_active && self.hunk_popup_file.as_deref() == Some(file))
        else {
            return Ok(None);
        };
        Self::validated_preview_patch(
            patch,
            &peek.source.header,
            &peek.source.hunks[peek.selected],
        )
        .map(Some)
    }

    fn validated_preview_patch(
        patch: &crate::app_git_display::GitFilePatch,
        header: &str,
        expected: &crate::app_git_display::GitDiffHunk,
    ) -> Result<String, String> {
        if patch.header != header || !patch.hunks.contains(expected) {
            return Err(
                "The file or Git index changed since this preview. Reopen the hunk and try again."
                    .into(),
            );
        }
        // Use the selected preview hunk, not an ambiguous deletion boundary
        // or a staged line that may no longer map into the worktree.
        Ok(format!("{}{}", patch.header, expected.text))
    }

    pub(crate) fn save_open_file_by_path(&mut self, path: &Path) -> Result<(), String> {
        let trim = self.trim_trailing_on_save;
        let newline = self.insert_final_newline;
        let paste_document = self.pending_paste_document();
        let editor = self
            .find_editor_mut_by_path(path)
            .ok_or_else(|| format!("No open editor for {}", path.display()))?;
        if paste_document == Some(editor.save_identity) {
            return Err(
                "Paste is still in progress; save after it finishes or cancel it first".into(),
            );
        }
        if let Some(error) = editor.save_content_error() {
            return Err(error.into());
        }
        let request = editor
            .background_save_request(trim, newline, false)
            .ok_or_else(|| format!("No file to save: {}", path.display()))?;
        if !self.queue_background_save_job(request) {
            return Err("The save could not start. Your edits remain unsaved; wait for the current file operation to finish.".into());
        }
        self.status_message = String::from("Saving...");
        self.saving_flash = Some(std::time::Instant::now());
        Ok(())
    }

    pub(crate) fn save_current_file(&mut self) {
        if self.amend_tab_is_active() {
            return;
        }
        if self
            .editor()
            .is_some_and(|editor| self.pending_paste_document() == Some(editor.save_identity))
        {
            self.notify_warn(
                "Paste is still being prepared; save after it finishes or cancel it first",
            );
            return;
        }
        if self.dispatch_extension_editor_command("save") {
            return;
        }
        // A different pane may have saved/edited this shared document since
        // this view last received input.
        let _ = self.editor_mut();
        if self
            .tabs
            .get(self.active_tab)
            .is_some_and(|tab| tab.kind != crate::app::TabKind::File)
        {
            self.notify("This view cannot be saved");
            return;
        }
        if self
            .editor()
            .is_some_and(|editor| self.pending_save_as.contains_key(&editor.save_identity))
        {
            self.notify(
                "Save As is still in progress. New edits remain unsaved until you save again.",
            );
            return;
        }
        if self.editor().and_then(|e| e.file_path.as_ref()).is_none() {
            self.save_as_active = true;
            self.save_as_query = self
                .explorer
                .root
                .join(
                    self.editor()
                        .and_then(|e| e.suggested_file_name.as_deref())
                        .unwrap_or("untitled.txt"),
                )
                .to_string_lossy()
                .to_string();
            if let Some(remote) = &self.remote_workspace {
                self.save_as_query = remote.initial_save_path(
                    self.editor()
                        .and_then(|editor| editor.suggested_file_name.as_deref()),
                );
            }
            self.save_as_cursor = self.save_as_query.len();
            self.save_as_selection_anchor = None;
            self.notify("Choose a file path to save");
            return;
        }
        // The common clean Ctrl+S path needs no request, worker or even a path
        // allocation. Cleanup options are cached against the saved checkpoint.
        if self.editor().is_some_and(|editor| {
            editor.file_path.as_deref().is_some_and(|path| {
                crate::remote::workspace::is_view_key(path)
                    && !editor.modified
                    && editor.save_content_error().is_none()
                    && !editor.disk_unavailable
                    && editor
                        .remote_checkpoint
                        .as_ref()
                        .is_some_and(|checkpoint| !checkpoint.conflicted)
                    && editor.saved_rope.is_some()
                    && editor.saved_save_options
                        == Some(
                            editor.save_options(
                                self.trim_trailing_on_save,
                                self.insert_final_newline,
                            ),
                        )
                    && !self.pending_file_saves.contains_key(path)
                    && !self.deferred_file_saves.contains_key(path)
                    && !self.remote_change_warnings.contains(path)
            })
        }) {
            return;
        }
        let path = self
            .editor()
            .and_then(|editor| editor.file_path.clone())
            .expect("active editor must have a file_path: None case returns early above");

        if crate::remote::workspace::is_view_key(&path) {
            if self.pending_file_saves.contains_key(&path)
                && let Some(request) = self.editor().and_then(|editor| {
                    editor.background_save_request(
                        self.trim_trailing_on_save,
                        self.insert_final_newline,
                        false,
                    )
                })
                && self.coalesce_identical_save(&request, self.workspace_generation)
            {
                return;
            }
        }

        // Formatting is work on edited text. A clean remote document can still
        // need newly enabled whitespace/newline cleanup, prepared locally below.
        if self.format_on_save
            && (!crate::remote::workspace::is_view_key(&path)
                || self.editor().is_some_and(|editor| editor.modified))
            && self.request_format(false, true)
        {
            return;
        }

        if let Err(err) = self.save_open_file_by_path(&path) {
            self.notify_error(format!("Error: {err}"));
            self.status_message = format!("Error saving: {err}");
        }
    }

    pub(crate) fn queue_background_save_job(
        &mut self,
        request: crate::editor::BackgroundSaveRequest,
    ) -> bool {
        self.queue_background_save_job_for_workspace(request, self.workspace_generation)
    }

    pub(crate) fn queue_background_save_job_for_workspace(
        &mut self,
        request: crate::editor::BackgroundSaveRequest,
        workspace_generation: u64,
    ) -> bool {
        if workspace_generation == self.workspace_generation
            && self.pending_paste_document() == Some(request.source_document_id)
        {
            return false;
        }
        self.queue_background_save_intent(request, workspace_generation, false)
    }

    pub(crate) fn queue_background_overwrite(
        &mut self,
        request: crate::editor::BackgroundSaveRequest,
    ) -> bool {
        self.queue_background_save_intent(request, self.workspace_generation, true)
    }

    fn coalesce_identical_save(
        &mut self,
        request: &crate::editor::BackgroundSaveRequest,
        generation: u64,
    ) -> bool {
        if self
            .pending_file_saves
            .get(&request.path)
            .is_some_and(|(current, intent)| *current == generation && intent.matches(request))
        {
            // Latest intent wins even if the user changed options and then
            // changed them back while the original write was still pending.
            self.deferred_file_saves.remove(&request.path);
            return true;
        }
        self.deferred_file_saves
            .get(&request.path)
            .is_some_and(|(current, previous)| {
                *current == generation && previous.same_intent(request)
            })
    }

    fn queue_background_save_intent(
        &mut self,
        request: crate::editor::BackgroundSaveRequest,
        workspace_generation: u64,
        overwrite: bool,
    ) -> bool {
        if overwrite
            && (self.pending_file_saves.contains_key(&request.path)
                || self.deferred_file_saves.contains_key(&request.path))
        {
            self.notify("Wait for this file's pending save before choosing Overwrite.");
            return false;
        }
        if crate::remote::workspace::is_view_key(&request.path) {
            if self
                .remote_workspace
                .as_ref()
                .is_none_or(|remote| !remote.client.connected())
            {
                self.notify_warn("Remote connection is unavailable. Your edits remain local; save again after reconnecting.");
                return false;
            }
            if self.remote_connection.checking.contains(&request.path) {
                self.notify("Checking this file after reconnecting. Your edits remain local; save again when the check finishes.");
                return false;
            }
        }
        if self
            .pending_save_as
            .contains_key(&request.source_document_id)
            || self
                .pending_save_as
                .values()
                .any(|(_, target)| Self::paths_may_share_entry(target, &request.path))
        {
            self.notify(
                "Save As is still in progress. New edits remain unsaved until you save again.",
            );
            return false;
        }
        if self.chat.rollback.mutating {
            self.notify_error("Wait for checkpoint capture or rollback before saving. Your edits remain in the buffer.");
            return false;
        }
        if self
            .chat
            .rollback
            .file_writes
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
        {
            self.notify_error(
                "Wait for the agent file write before saving. Your edits remain in the buffer.",
            );
            return false;
        }
        if !overwrite && self.coalesce_identical_save(&request, workspace_generation) {
            return true;
        }
        self.chat.rollback.note_user_save(&request.path);
        // A reload started before this save must never restore its older disk
        // snapshot after the save makes the editor clean.
        self.refresh_pending_file_reload(request.path.clone());
        if workspace_generation == self.workspace_generation {
            // Typing after a save request needs its own undo group even when
            // the write is slow or queued behind another save. This retains
            // the exact snapshot that will become the new disk checkpoint.
            for tab in self.tabs.iter_mut().chain(
                self.groups
                    .iter_mut()
                    .flat_map(|group| group.tabs.iter_mut()),
            ) {
                if tab.editor.file_path.as_ref() == Some(&request.path)
                    && tab.editor.content_version == request.source_content_version
                    && tab.editor.rope.is_instance(&request.rope)
                {
                    tab.editor.break_undo_group();
                }
            }
        }
        let path = request.path.clone();
        if self.pending_file_saves.contains_key(&path) {
            // A later explicit Save supersedes the queued request even when
            // text versions match: encoding and save options may have changed,
            // or the document may have been closed and reopened in between.
            self.deferred_file_saves
                .insert(path, (workspace_generation, request));
            return true;
        }
        let request = std::sync::Arc::new(request);
        self.pending_file_saves.insert(
            path.clone(),
            (
                workspace_generation,
                crate::editor::SaveIntent::new(request.clone()),
            ),
        );
        let sender = self.background.sender.clone();
        let activity_path = path.clone();
        let remote = self
            .remote_workspace
            .clone()
            .filter(|_| crate::remote::workspace::is_view_key(&path));
        let mut known_metadata = None;
        let allow_noop = !overwrite && !self.remote_save_needs_validation(&path);
        let mut checkpoint = remote.as_ref().and_then(|_| {
            self.tabs
                .iter()
                .chain(self.groups.iter().flat_map(|group| &group.tabs))
                .find(|tab| tab.editor.save_identity == request.source_document_id)
                .and_then(|tab| {
                    if allow_noop && !tab.editor.disk_unavailable {
                        known_metadata =
                            Some((tab.editor.file_size, tab.editor.last_disk_modified));
                    }
                    Some((
                        tab.editor.remote_checkpoint.clone()?,
                        tab.editor.saved_rope.clone()?,
                        tab.editor.saved_encoding,
                    ))
                })
        });
        self.background.save_for_file(&activity_path, move || {
            let mut request = request;
            // Rebase deferred saves against the editor's previous checkpoint,
            // separately from the fresh disk snapshot an overwrite validates.
            let previous_disk = request.expected_disk.clone();
            let source_content_version = request.source_content_version;
            let mut remote_size = None;
            let mut remote_checkpoint = None;
            let mut remote_modified = None;
            let result = (|| {
                if overwrite {
                    checkpoint = crate::app_save_conflict::prepare_overwrite(
                        std::sync::Arc::make_mut(&mut request),
                        remote.as_ref(),
                    )?;
                }
                match remote {
                    Some(remote) => remote
                        .save_progress(
                            &request,
                            checkpoint,
                            known_metadata,
                            crate::remote::text::progress(
                                sender.clone(),
                                workspace_generation,
                                path.clone(),
                                true,
                            ),
                        )
                        .map(|saved| {
                            remote_size = Some(saved.size);
                            remote_checkpoint = Some(saved.checkpoint);
                            remote_modified = saved.modified;
                            crate::editor::save::SavedFile {
                                rope: saved.rope,
                                metadata: None,
                                transformed_lines: saved.transformed_lines,
                                disk_written: saved.disk_written,
                            }
                        }),
                    None => crate::editor::write_background_save(&request),
                }
            })();
            let transformed_lines = result
                .as_ref()
                .ok()
                .and_then(|saved| saved.transformed_lines);
            let disk_written = result.as_ref().is_ok_and(|saved| saved.disk_written);
            let metadata = result
                .as_ref()
                .ok()
                .and_then(|saved| saved.metadata.as_ref());
            let last_disk_modified = metadata
                .and_then(|metadata| metadata.modified().ok())
                .or(remote_modified);
            let file_size = remote_size.or_else(|| metadata.map(std::fs::Metadata::len));
            let (saved_rope, error) = match result {
                Ok(saved) => (Some(saved.rope), None),
                Err(error) => (None, Some(error)),
            };
            let result = crate::background::BackgroundResult::FileSaved {
                source_document_id: request.source_document_id,
                workspace_generation,
                path,
                error,
                last_disk_modified,
                file_size,
                source_content_version,
                source_rope: request.rope.clone(),
                previous_disk,
                saved_encoding: request.encoding,
                transformed_lines,
                disk_written,
                saved_rope,
            };
            let result = match remote_checkpoint {
                Some(checkpoint) => crate::background::BackgroundResult::RemoteFileResult {
                    checkpoint,
                    result: Box::new(result),
                },
                None => result,
            };
            let _ = sender.send(result); // Receiver may have closed.
        });
        true
    }

    /// Refresh branch/ahead-behind state only after an explicit repository
    /// invalidation (startup, folder switch, Git action, or `.git` watcher
    /// event). Stable workspaces never run a branch timer.
    pub(crate) fn refresh_git_branch_async(&mut self) {
        if self.remote_workspace.is_some() {
            return;
        }
        if !self.source_control_enabled {
            return;
        }
        if self.repositories.discovered && self.repositories.active.is_none() {
            return;
        }
        if self.defer_git_work(crate::app_workspaces::GitWork::Branch) {
            return;
        }
        if self.bg_git_branch_running {
            self.bg_git_branch_pending = true;
            return;
        }
        self.bg_git_branch_running = true;
        let root = self.source_control_root().to_owned();
        let sender = self.repository_sender();
        self.background.spawn("git-branch", move || {
            if sender.is_cancelled() {
                return;
            }
            let result = git2::Repository::open(&root)
                .ok()
                .and_then(|repo| {
                    if sender.is_cancelled() {
                        return None;
                    }
                    let branch_name = crate::git_repositories::branch_name(&repo).ok()?;
                    let local_oid = repo.head().ok().and_then(|head| head.target());
                    let ahead_behind = local_oid.and_then(|local_oid| {
                        repo.find_branch(&branch_name, git2::BranchType::Local)
                            .ok()
                            .and_then(|branch| branch.upstream().ok())
                            .and_then(|upstream| upstream.get().target())
                            .and_then(|remote_oid| {
                                repo.graph_ahead_behind(local_oid, remote_oid).ok()
                            })
                    });
                    let sync_info = match ahead_behind {
                        Some((ahead, behind)) if ahead > 0 && behind > 0 => {
                            format!(" ↑{ahead} ↓{behind}")
                        }
                        Some((ahead, 0)) if ahead > 0 => format!(" ↑{ahead}"),
                        Some((0, behind)) if behind > 0 => format!(" ↓{behind}"),
                        _ => String::new(),
                    };
                    Some(format!("{branch_name}{sync_info}"))
                })
                .unwrap_or_default();
            let _ = sender.send(crate::background::BackgroundResult::GitBranch(result));
        });
    }

    /// Async version: compute git line diff in background thread.
    pub(crate) fn refresh_git_line_status_async(&mut self) {
        if !self.source_control_enabled {
            return;
        }
        if self.active_diff_uses_snapshot_target() {
            return;
        }
        if self.defer_git_work(crate::app_workspaces::GitWork::Lines) {
            return;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let editor = if tab.kind == crate::app::TabKind::MarkdownPreview {
            let Some(source) = self
                .markdown_preview_source_location()
                .and_then(|location| self.tab_at_location(location))
            else {
                return;
            };
            &source.editor
        } else {
            &tab.editor
        };
        if editor.bg_loading || editor.large_file_mode || editor.encoding == "Binary" {
            return;
        }
        let Some(file_path) = editor.file_path.clone() else {
            return;
        };
        let line_count = editor.rope.len_lines();
        let saved_snapshot = editor
            .saved_rope
            .clone()
            .unwrap_or_else(|| editor.rope.clone());
        let insertion_anchors = editor.saved_insertion_anchors.clone();
        let previous_index = editor.git_index_line_status().cloned();
        let include_untracked = self.sc_visibility.untracked;
        if self.bg_git_diff_running {
            self.bg_git_diff_pending = true;
            return;
        }

        self.bg_git_diff_running = true;
        let hint = self.repository_hint_for_path(&file_path);
        let sender = self.source_control_sender();
        let log = self.git_output();
        let prepare = move |path: &Path, head: Option<&str>, index: Option<&str>, conflicted| {
            // The editor decodes away a UTF-8 BOM. Compare Git blobs in the
            // same representation as the saved buffer in both workspaces.
            let head = head.unwrap_or_default();
            let head = head.strip_prefix('\u{feff}').unwrap_or(head);
            let index_text = index.unwrap_or_default();
            let index_text = index_text.strip_prefix('\u{feff}').unwrap_or(index_text);
            let head_lines: Vec<_> = head.lines().collect();
            let index_lines: Vec<_> = index_text.lines().collect();
            let saved = saved_snapshot.to_string();
            let worktree_lines: Vec<_> = saved.lines().collect();
            let anchors = insertion_anchors
                .as_ref()
                .map_or(&[][..], |anchors| anchors.rows(&saved_snapshot));
            let staged = if conflicted {
                Vec::new()
            } else {
                compute_line_diff(&head_lines, &index_lines)
            };
            let (projected, unstaged) =
                compute_worktree_line_diffs(&staged, &index_lines, &worktree_lines, anchors);
            let mut status = crate::editor::PreparedGitLineStatus::from_diffs(
                if conflicted {
                    saved_snapshot.len_lines()
                } else {
                    line_count
                },
                &projected,
                &unstaged,
            );
            if conflicted {
                status.conflict_source = Some(saved_snapshot.clone());
                status
            } else if index.is_some() {
                status.with_index(
                    path,
                    index_text,
                    &staged,
                    &saved_snapshot,
                    previous_index.as_ref(),
                )
            } else {
                status
            }
        };
        if let Some(remote) = self.remote_workspace.clone() {
            self.background.spawn("remote-git-line-diff", move || {
                let mut untracked = false;
                let result = remote
                    .git_sources(&file_path, hint.as_deref(), false)
                    .ok()
                    .and_then(|sources| {
                        untracked = !sources.conflicted
                            && sources.head.is_none()
                            && sources.index.is_none();
                        if sources.ignored
                            || (untracked && !include_untracked)
                            || sender.is_cancelled()
                        {
                            return None;
                        }
                        Some(prepare(
                            &file_path,
                            sources.head.as_deref(),
                            sources.index.as_deref(),
                            sources.conflicted,
                        ))
                    });
                let mut status = result.unwrap_or_else(|| {
                    crate::editor::PreparedGitLineStatus::from_diffs(
                        if untracked && !include_untracked {
                            0
                        } else {
                            line_count
                        },
                        &[],
                        &[],
                    )
                });
                status.untracked = untracked;
                let _ = sender
                    .send(crate::background::BackgroundResult::GitLineDiff { file_path, status });
            });
            return;
        }
        self.background.spawn("git-line-diff", move || {
            if sender.is_cancelled() {
                return;
            }
            let mut operation = None;
            let mut untracked = false;
            let result = (|| {
                let repo =
                    crate::git_repositories::open_file_repository(&file_path, hint.as_deref())
                        .ok()?;
                if sender.is_cancelled() {
                    return None;
                }
                let workdir = repo.workdir()?.to_path_buf();
                let rel_path = repository_relative_path(&workdir, &file_path)?;

                // Missing HEAD/index content also occurs for ignored files.
                // Only genuine untracked files should diff against an empty base.
                // Git status keeps tracked files visible even if an ignore rule matches.
                let status = repo.status_file(&rel_path).ok()?;
                // Staged additions/deletions and conflicts remain tracked;
                // only a purely new worktree path is excluded by this setting.
                untracked = status == git2::Status::WT_NEW;
                if status.is_ignored() || (untracked && !include_untracked) {
                    return None;
                }
                if sender.is_cancelled() {
                    return None;
                }
                operation = Some(crate::git_output::native(
                    &log,
                    "Read line diff",
                    &file_path,
                ));

                let (index_content, conflicted) = line_diff_index_content(&repo, &rel_path).ok()?;
                let head_content = if conflicted {
                    None
                } else {
                    head_file_content(&repo, &rel_path, false).ok()?
                };

                if sender.is_cancelled() {
                    return None;
                }
                Some(prepare(
                    &file_path,
                    head_content.as_deref(),
                    index_content.as_deref(),
                    conflicted,
                ))
            })();

            if !sender.is_cancelled()
                && let Some(operation) = operation
            {
                operation.completed(
                    if result.is_some() {
                        "Line changes prepared"
                    } else {
                        "No Git line changes available"
                    }
                    .into(),
                );
            }
            // Empty results also clear markers left by a previous repository
            // state. Hidden untracked files need no per-line allocation.
            let mut status = result.unwrap_or_else(|| {
                crate::editor::PreparedGitLineStatus::from_diffs(
                    if untracked && !include_untracked {
                        0
                    } else {
                        line_count
                    },
                    &[],
                    &[],
                )
            });
            status.untracked = untracked;
            // Error OK: receiver dropped means no listener
            let _ =
                sender.send(crate::background::BackgroundResult::GitLineDiff { file_path, status });
        });
    }

    pub(crate) fn git_stash_save(&mut self) {
        let entered_message = self.source_control_commit_msg.trim().to_string();
        let stash_message = if entered_message.is_empty() {
            "WIP on vtcode".to_string()
        } else {
            entered_message.clone()
        };
        let label = if entered_message.is_empty() {
            "WIP".to_string()
        } else {
            entered_message
        };
        self.queue_git_task(
            "git-stash",
            "stash",
            crate::git_tasks::Task::Stash {
                stash_message,
                label,
            },
        );
    }

    pub(crate) fn git_stash_pop(&mut self) {
        self.queue_git_task(
            "git-stash-pop",
            "stash pop",
            crate::git_tasks::Task::StashPop,
        );
    }

    // format_time_ago moved to app_git_display.rs
}

// Diff display functions moved to app_git_display.rs

#[cfg(test)]
#[path = "app_git_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "app_git_commit_tests.rs"]
mod commit_tests;

#[cfg(test)]
#[path = "git_amend_tests.rs"]
mod amend_tests;

#[cfg(test)]
#[path = "source_control_loading_tests.rs"]
mod loading_tests;

/// Index and worktree text of `file`, line endings normalized.
fn read_index_and_worktree_text_at(
    repo: &git2::Repository,
    rel_path: &Path,
    file: &Path,
) -> Result<(String, String), String> {
    let index_text = if let Ok(index) = repo.index() {
        if let Some(entry) = index.get_path(rel_path, 0) {
            if let Ok(blob) = repo.find_blob(entry.id) {
                String::from_utf8_lossy(blob.content()).into_owned()
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let worktree_text = std::fs::read_to_string(file)
        .map_err(|err| format!("Failed to read {}: {err}", file.display()))?;
    // Git's index commonly uses LF while a Windows buffer uses CRLF.
    // Match the gutter's line comparison without treating every line as
    // changed or losing the index/buffer mapping for staged hunks.
    let normalize = |text: String| {
        if text.contains("\r\n") {
            text.replace("\r\n", "\n")
        } else {
            text
        }
    };
    Ok((normalize(index_text), normalize(worktree_text)))
}
