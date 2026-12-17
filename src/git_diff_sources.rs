//! Compare Git object identities before opening/decompressing immutable blobs.
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Revisions {
    pub base: Option<[u8; 20]>,
    pub index: Option<[u8; 20]>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Sources {
    pub revisions: Revisions,
    // None means missing, unchanged, or identical to base (for index).
    // Object IDs distinguish these cases without duplicate blob payloads.
    pub base: Option<Arc<str>>,
    pub index: Option<Arc<str>>,
}

impl Sources {
    /// Initial responses contain the bytes. Conditional callers must instead
    /// retain their cached contents when the corresponding object ID matches.
    pub(crate) fn index_content(&self) -> &str {
        self.index
            .as_deref()
            .or_else(|| {
                (self.revisions.index == self.revisions.base)
                    .then_some(self.base.as_deref())
                    .flatten()
            })
            .unwrap_or_default()
    }
}

/// Replace the staged text of `file` without touching the working tree, as
/// `git update-index --cacheinfo` does. The text came from the index blob, so
/// it is stored as given, without clean filters or line-ending conversion.
pub(crate) fn write_index(
    file: &Path,
    repository: Option<&Path>,
    text: &str,
) -> Result<(), String> {
    let repo = crate::git_repositories::open_file_repository(file, repository)
        .map_err(|error| format!("Git repository not found: {error}"))?;
    let workdir = repo
        .workdir()
        .ok_or("Bare repositories are not supported")?;
    let relative = crate::app_git::repository_relative_path(workdir, file)
        .ok_or_else(|| format!("{} is not inside the repository", file.display()))?;
    let mut index = repo
        .index()
        .map_err(|error| format!("Cannot read Git index: {error}"))?;
    index
        .read(false)
        .map_err(|error| format!("Cannot read Git index: {error}"))?;
    if (1..=3).any(|stage| index.get_path(&relative, stage).is_some()) {
        return Err("Resolve the merge conflict before editing the staged version".into());
    }
    let mut entry = index
        .get_path(&relative, 0)
        .filter(|entry| {
            entry.flags_extended & git2::IndexEntryExtendedFlag::INTENT_TO_ADD.bits() == 0
        })
        .ok_or("The file is no longer staged")?;
    // The editor showed the staged blob decoded as UTF-8. Writing back text
    // decoded lossily would silently change the other bytes.
    let current = repo
        .find_blob(entry.id)
        .map_err(|error| format!("Cannot read Git blob: {error}"))?;
    if current.is_binary() || std::str::from_utf8(current.content()).is_err() {
        return Err("The staged version is not UTF-8 text and cannot be edited here".into());
    }
    // Stat data describes the old blob. Cleared, Git compares the working tree
    // by content instead of assuming an unchanged file matches the new blob.
    let zero = git2::IndexTime::new(0, 0);
    (entry.ctime, entry.mtime) = (zero, zero);
    (entry.dev, entry.ino, entry.uid, entry.gid) = (0, 0, 0, 0);
    index
        .add_frombuffer(&entry, text.as_bytes())
        .and_then(|()| index.write())
        .map_err(|error| format!("Cannot write Git index: {error}"))
}

pub(crate) fn read(
    repo: &git2::Repository,
    relative: &Path,
    staged: bool,
    known: Option<Revisions>,
) -> Result<Sources, String> {
    let index = crate::app_git::index_file_id(repo, relative)?;
    let base = if staged {
        crate::app_git::head_file_id(repo, relative, true)?
    } else {
        index
    };
    let bytes = |id: git2::Oid| <[u8; 20]>::try_from(id.as_bytes()).unwrap();
    let revisions = Revisions {
        base: base.map(bytes),
        index: index.map(bytes),
    };
    let base_changed = known.is_none_or(|known| known.base != revisions.base);
    let index_changed = staged && known.is_none_or(|known| known.index != revisions.index);
    let base_content = if base_changed {
        crate::app_git::blob_file_content(repo, base)?
    } else {
        None
    };
    let index_content = if index_changed {
        if base == index {
            None
        } else {
            crate::app_git::blob_file_content(repo, index)?
        }
    } else {
        None
    };
    Ok(Sources {
        revisions,
        base: base_content,
        index: index_content,
    })
}
