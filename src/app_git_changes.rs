use crate::{
    app::GitFileChange,
    background::{CancellationToken, GitActionOutcome},
};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

fn message<P: AsRef<Path>>(action: &str, changes: &[GitFileChange<P>]) -> String {
    if changes.len() == 1 {
        format!("{action}: {}", changes[0].path.as_ref().display())
    } else {
        format!("{action} {} files", changes.len())
    }
}

fn expand_directories<P: AsRef<Path>>(
    repo: &git2::Repository,
    changes: &[GitFileChange<P>],
) -> Result<Vec<GitFileChange<PathBuf>>, String> {
    let workdir = if changes.iter().any(|change| change.directory) {
        super::ignore_working_copies(repo).map_err(|error| error.to_string())?;
        Some(
            std::fs::canonicalize(repo.workdir().ok_or("Bare repository")?)
                .map_err(|error| error.to_string())?,
        )
    } else {
        None
    };
    let mut expanded = Vec::new();
    let mut seen = BTreeSet::new();
    for change in changes {
        if !change.directory {
            let change = GitFileChange {
                path: change.path.as_ref().to_owned(),
                original_path: change
                    .original_path
                    .as_ref()
                    .map(|path| path.as_ref().to_owned()),
                status: change.status,
                staged: change.staged,
                directory: false,
            };
            if seen.insert(change.path.clone()) {
                expanded.push(change);
            }
            continue;
        }
        let relative: PathBuf = change.path.as_ref().components().collect();
        if relative.as_os_str().is_empty() || change.staged || change.status != '?' {
            return Err("Invalid untracked directory".into());
        }
        for path in untracked_paths(repo, workdir.as_ref().unwrap(), &relative)? {
            if seen.insert(path.clone()) {
                expanded.push(GitFileChange {
                    path,
                    original_path: None,
                    status: '?',
                    staged: false,
                    directory: false,
                });
            }
        }
    }
    Ok(expanded)
}

fn untracked_paths(
    repo: &git2::Repository,
    workdir: &Path,
    directory: &Path,
) -> Result<Vec<PathBuf>, String> {
    worktree_path(workdir, directory)?;
    let mut options = git2::StatusOptions::new();
    options
        .show(git2::StatusShow::Workdir)
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .disable_pathspec_match(true)
        .pathspec(directory);
    let statuses = repo
        .statuses(Some(&mut options))
        .map_err(|error| error.to_string())?;
    Ok(statuses
        .iter()
        .filter(|entry| entry.status().contains(git2::Status::WT_NEW))
        .filter_map(|entry| {
            entry
                .index_to_workdir()
                .and_then(|delta| delta.new_file().path())
        })
        .map(|path| path.components().collect::<PathBuf>())
        .filter(|path| path.starts_with(directory))
        .collect())
}

pub(crate) fn list_untracked_folder(
    root: &Path,
    directory: &Path,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, String> {
    if cancel.is_cancelled() {
        return Ok(Vec::new());
    }
    let repo = git2::Repository::open(root).map_err(|error| error.to_string())?;
    super::ignore_working_copies(&repo).map_err(|error| error.to_string())?;
    let workdir = std::fs::canonicalize(repo.workdir().ok_or("Bare repository")?)
        .map_err(|error| error.to_string())?;
    let path = worktree_path(&workdir, directory)?;
    if path
        .symlink_metadata()
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(Vec::new());
    }
    let mut paths = untracked_paths(&repo, &workdir, directory)?;
    paths.retain(|path| path != directory);
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

pub(crate) fn stage<P: AsRef<Path>>(
    root: &Path,
    changes: &[GitFileChange<P>],
) -> Result<GitActionOutcome, String> {
    let repo = git2::Repository::open(root).map_err(|error| error.to_string())?;
    let expanded = expand_directories(&repo, changes)?;
    let changes = expanded.as_slice();
    let mut index = repo.index().map_err(|error| error.to_string())?;
    for change in changes {
        let path = change.path.as_ref();
        if (1..=3).any(|stage| index.get_path(path, stage).is_some()) {
            check_conflict_file(&repo, path)?;
            stage_resolved_conflict(&repo, &mut index, path)?;
            continue;
        }
        if change.status == 'D'
            || change.is_unmerged()
                && repo.workdir().is_some_and(|root| {
                    std::fs::symlink_metadata(root.join(path))
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                })
        {
            index.remove_path(path)
        } else {
            index.add_path(path)
        }
        .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    index.write().map_err(|error| error.to_string())?;
    Ok(GitActionOutcome {
        message: message("Staged", changes),
        refresh_line_status: true,
        ..Default::default()
    })
}

pub(crate) fn conflict_status(
    repo: &git2::Repository,
    index: Option<&git2::Index>,
    workdir: Option<&Path>,
    path: &Path,
    cancel: &crate::background::CancellationToken,
) -> char {
    let resolved = (|| {
        let index = index?;
        let ours = index.get_path(path, 2)?;
        let theirs = index.get_path(path, 3)?;
        // Deletions, gitlinks, and mode-only conflicts can lack markers before
        // the user has made a decision. A checkmark is for saved text content.
        if ours.id == theirs.id
            || ![ours.mode, theirs.mode]
                .iter()
                .all(|mode| matches!(mode, 0o100644 | 0o100755))
            || cancel.is_cancelled()
        {
            return None;
        }
        let full = worktree_path(workdir?, path).ok()?;
        let (file, metadata) = vtcode::file_source::open_regular_file_no_follow(&full).ok()?;
        let saved = crate::editor::decode_text_source(file, metadata, &full, Some(cancel)).ok()?;
        (saved.encoding != "Binary"
            && !crate::merge_conflicts::has_markers_in_text(&saved.rope)
            && [ours.id, theirs.id]
                .iter()
                .all(|id| repo.find_blob(*id).is_ok_and(|blob| !blob.is_binary())))
        .then_some(())
    })()
    .is_some();
    if resolved {
        crate::app::SAVED_CONFLICT_RESOLUTION
    } else {
        '!'
    }
}

fn stage_resolved_conflict(
    repo: &git2::Repository,
    index: &mut git2::Index,
    path: &Path,
) -> Result<(), String> {
    // add_all can treat conflicted gitlinks as deletions; add_path can retain
    // their conflict stages. Remove them explicitly, preserving Git's REUC
    // resolution history, before adding the resolved file/link/commit.
    index.remove_path(path).map_err(|error| error.to_string())?;
    let absent_or_directory = repo.workdir().is_some_and(|root| {
        let full = root.join(path);
        let metadata = std::fs::symlink_metadata(&full);
        metadata
            .as_ref()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            || metadata.is_ok_and(|metadata| metadata.is_dir())
                && std::fs::symlink_metadata(full.join(".git"))
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    });
    // A file/directory resolution removes the old file. Stage All's ordinary
    // traversal adds its children; a gitlink is added explicitly above that scan.
    if !absent_or_directory {
        index
            .add_path(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

fn check_conflict_file(repo: &git2::Repository, path: &Path) -> Result<(), String> {
    let Some(workdir) = repo.workdir() else {
        return Err("Cannot resolve conflicts in a bare repository".into());
    };
    let workdir = std::fs::canonicalize(workdir).map_err(|error| error.to_string())?;
    let full = worktree_path(&workdir, path)?;
    match std::fs::symlink_metadata(&full) {
        // Git stages a link itself, or a submodule's checked-out commit. Neither
        // is a text file to inspect, and a special device/pipe must not be opened.
        Ok(metadata) if metadata.file_type().is_symlink() || metadata.is_dir() => return Ok(()),
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
        Ok(_) => {}
    }
    let file = match std::fs::File::open(&full) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    if crate::merge_conflicts::has_markers_in_reader(file).map_err(|error| error.to_string())? {
        return Err(format!(
            "Resolve all conflict markers in {} and save the file before staging",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn prepare_conflicts_for_stage_all(
    repo: &git2::Repository,
    index: &mut git2::Index,
) -> Result<(), String> {
    if !index.has_conflicts() {
        return Ok(());
    }
    let mut paths = BTreeSet::new();
    for conflict in index.conflicts().map_err(|error| error.to_string())? {
        let conflict = conflict.map_err(|error| error.to_string())?;
        for entry in [conflict.our, conflict.their, conflict.ancestor]
            .into_iter()
            .flatten()
        {
            paths.insert(entry.path);
        }
    }
    let mut checked = Vec::with_capacity(paths.len());
    for path in paths {
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(&path))
        };
        #[cfg(not(unix))]
        let path = std::str::from_utf8(&path)
            .map_err(|_| "Resolve this non-UTF-8 conflict path with Git")?;
        check_conflict_file(repo, path.as_ref())?;
        checked.push(PathBuf::from(path));
    }
    // Validate every path before modifying even the in-memory index. No file
    // is rescanned, and failures leave the on-disk index untouched.
    for path in checked {
        stage_resolved_conflict(repo, index, &path)?;
    }
    Ok(())
}

fn reset_index_paths<'a, P: AsRef<Path> + 'a>(
    repo: &git2::Repository,
    index: &mut git2::Index,
    changes: impl Iterator<Item = &'a GitFileChange<P>>,
) -> Result<(), String> {
    let mut head_index = git2::Index::new().map_err(|error| error.to_string())?;
    match repo.head().and_then(|head| head.peel_to_tree()) {
        Ok(tree) => head_index
            .read_tree(&tree)
            .map_err(|error| error.to_string())?,
        Err(error)
            if matches!(
                error.code(),
                git2::ErrorCode::NotFound | git2::ErrorCode::UnbornBranch
            ) => {}
        Err(error) => return Err(error.to_string()),
    }
    // Index lookups are literal: brackets or other glob characters in a
    // selected filename must never affect neighboring files.
    for path in changes.flat_map(GitFileChange::native_paths) {
        if let Some(entry) = head_index.get_path(path, 0) {
            index.add(&entry).map_err(|error| error.to_string())?;
        } else if index.get_path(path, 0).is_some() {
            index.remove_path(path).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

pub(crate) fn unstage<P: AsRef<Path>>(
    root: &Path,
    changes: &[GitFileChange<P>],
) -> Result<GitActionOutcome, String> {
    let repo = git2::Repository::open(root).map_err(|error| error.to_string())?;
    let mut index = repo.index().map_err(|error| error.to_string())?;
    reset_index_paths(&repo, &mut index, changes.iter())?;
    index.write().map_err(|error| error.to_string())?;
    Ok(GitActionOutcome {
        message: message("Unstaged", changes),
        refresh_line_status: true,
        ..Default::default()
    })
}

fn worktree_path(workdir: &Path, relative: &Path) -> Result<PathBuf, String> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("Discard target is not a repository-relative file".into());
    }
    let path = workdir.join(relative);
    // Resolve the parent, not the leaf: discarding a symlink removes the link,
    // while a symlinked parent must not redirect deletion outside the worktree.
    let mut parent = path.parent();
    while let Some(directory) = parent {
        match std::fs::canonicalize(directory) {
            Ok(resolved) if resolved.starts_with(workdir) => return Ok(path),
            Ok(_) => return Err(format!("{} is outside the repository", relative.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                parent = directory.parent()
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("Cannot resolve discard target".into())
}

pub(crate) fn discard<P: AsRef<Path>>(
    root: &Path,
    changes: &[GitFileChange<P>],
) -> Result<GitActionOutcome, String> {
    let repo = git2::Repository::open(root).map_err(|error| error.to_string())?;
    let workdir = std::fs::canonicalize(
        repo.workdir()
            .ok_or("Bare repositories cannot discard files")?,
    )
    .map_err(|error| error.to_string())?;
    let expanded = expand_directories(&repo, changes)?;
    let mut cleanup = BTreeSet::new();
    for directory in changes.iter().filter(|change| change.directory) {
        for change in &expanded {
            for parent in change
                .path
                .ancestors()
                .skip(1)
                .take_while(|path| path.starts_with(directory.path.as_ref()))
            {
                cleanup.insert(parent.to_owned());
            }
        }
    }
    let changes = expanded.as_slice();
    let mut index = repo.index().map_err(|error| error.to_string())?;
    let mut paths: BTreeSet<PathBuf> = BTreeSet::new();
    for change in changes {
        for relative in change.native_paths() {
            let path = worktree_path(&workdir, relative)?;
            if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir())
                || index
                    .get_path(relative, 0)
                    .is_some_and(|entry| entry.mode == 0o160000)
            {
                return Err(format!(
                    "Cannot discard directory or submodule: {}",
                    relative.display()
                ));
            }
            paths.insert(relative.to_owned());
        }
        if !change.staged {
            let tracked = index.get_path(change.path.as_ref(), 0).is_some();
            if tracked == (change.status == '?') {
                return Err(format!(
                    "{} changed staging state; refresh and try again",
                    change.path.display()
                ));
            }
        }
    }
    let mut staged = changes.iter().filter(|change| change.staged).peekable();
    if staged.peek().is_some() {
        reset_index_paths(&repo, &mut index, staged)?;
        index.write().map_err(|error| error.to_string())?;
    }
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force().disable_pathspec_match(true);
    let mut restore = false;
    let mut delete = Vec::new();
    for relative in paths {
        if index.get_path(&relative, 0).is_some() {
            checkout.path(&relative);
            restore = true;
        } else {
            delete.push(worktree_path(&workdir, &relative)?);
        }
    }
    if restore {
        // Unstaged edits restore the index version, preserving staged work.
        repo.checkout_index(Some(&mut index), Some(&mut checkout))
            .map_err(|error| error.to_string())?;
    }
    for path in delete {
        if let Err(error) = std::fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("{}: {error}", path.display()));
            }
        }
    }
    let mut cleanup: Vec<_> = cleanup.into_iter().collect();
    cleanup.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for relative in cleanup {
        if let Ok(path) = worktree_path(&workdir, &relative)
            && std::fs::symlink_metadata(&path)
                .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        {
            // Only remove empty directories; ignored or newly staged files survive.
            let _ = std::fs::remove_dir(path);
        }
    }
    Ok(GitActionOutcome {
        message: message("Discarded", changes),
        refresh_explorer: true,
        refresh_line_status: true,
        reload_all_clean_files: true,
        ..Default::default()
    })
}
