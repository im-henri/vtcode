//! Project the topological walk onto the file's ancestry. Only the paths at
//! the tips of the unfinished branches are needed between pages.
use std::path::{Path, PathBuf};

use git2::{Commit, Error, Oid, Repository, Tree};
use rustc_hash::FxHashMap;

use super::GraphLanes;

pub(super) struct FileHistory {
    pending: FxHashMap<Oid, PathBuf>,
}

fn state(tree: &Tree<'_>, path: &Path) -> Result<Option<(Oid, i32)>, Error> {
    match tree.get_path(path) {
        Ok(entry) if entry.kind() == Some(git2::ObjectType::Tree) => Ok(None),
        Ok(entry) => Ok(Some((entry.id(), entry.filemode_raw()))),
        Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl FileHistory {
    pub(super) fn new(repo: &Repository, head: Oid, mut path: PathBuf) -> Result<Self, Error> {
        // Keep the requested working name in the UI across a staged rename.
        // After the commit, the next refresh will find that name in HEAD.
        let tree = repo.find_commit(head)?.tree()?;
        if state(&tree, &path)?.is_none()
            && repo.index()?.get_path(&path, 0).is_some()
            && let Some(old) =
                super::rename_source(repo.diff_tree_to_index(Some(&tree), None, None)?, &path)?
        {
            path = old;
        }
        let mut pending = FxHashMap::default();
        pending.insert(head, path);
        Ok(Self { pending })
    }

    pub(super) fn finished(&self) -> bool {
        self.pending.is_empty()
    }

    pub(super) fn row(
        &mut self,
        repo: &Repository,
        commit: &Commit<'_>,
        lanes: &mut GraphLanes,
    ) -> Result<Option<(String, String)>, Error> {
        let id = commit.id();
        let Some(path) = self.pending.remove(&id) else {
            return Ok(None);
        };
        let tree = commit.tree()?;
        let current = state(&tree, &path)?;
        let mut parents = Vec::new();
        for index in 0..commit.parent_count() {
            let parent = commit.parent(index)?;
            let parent_tree = parent.tree()?;
            let previous = state(&parent_tree, &path)?;
            if previous == current {
                // Like Git's simplified path history, follow the parent whose
                // version the merge kept. Splice invisible rows out of the graph.
                self.pending.insert(parent.id(), path);
                for lane in &mut lanes.0 {
                    if *lane == Some(id) {
                        *lane = Some(parent.id());
                    }
                }
                return Ok(None);
            }
            parents.push((parent.id(), parent_tree, previous.is_some()));
        }
        if current.is_none() && parents.is_empty() {
            return Ok(None);
        }

        let mut ancestors = Vec::new();
        for (parent, parent_tree, existed) in parents {
            // Only pay for rename detection when the path appeared. A new
            // file ends this lineage, even if an older file reused its name.
            let previous_path = if existed {
                path.clone()
            } else if let Some(old) = super::rename_source(
                repo.diff_tree_to_tree(Some(&parent_tree), Some(&tree), None)?,
                &path,
            )? {
                old
            } else {
                continue;
            };
            self.pending.insert(parent, previous_path);
            ancestors.push(parent);
        }
        Ok(Some((
            lanes.row(id, ancestors.into_iter()),
            path.to_string_lossy().replace('\\', "/"),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::App, git_history::PAGE_SIZE};
    use std::time::Duration;

    fn commit(repo: &Repository, message: &str, value: Option<&str>, parents: &[Oid]) -> Oid {
        let mut tree = repo.treebuilder(None).unwrap();
        if let Some(value) = value {
            tree.insert("target", repo.blob(value.as_bytes()).unwrap(), 0o100644)
                .unwrap();
        }
        tree.insert("other", repo.blob(message.as_bytes()).unwrap(), 0o100644)
            .unwrap();
        let tree = repo.find_tree(tree.write().unwrap()).unwrap();
        let parents = parents
            .iter()
            .map(|id| repo.find_commit(*id).unwrap())
            .collect::<Vec<_>>();
        let sig = git2::Signature::now("History", "test@example.com").unwrap();
        repo.commit(
            None,
            &sig,
            &sig,
            message,
            &tree,
            &parents.iter().collect::<Vec<_>>(),
        )
        .unwrap()
    }

    fn history(repo: &Repository, head: Oid) -> App {
        repo.set_head_detached(head).unwrap();
        let mut app = App::new(repo.workdir().unwrap().to_owned());
        app.git_history.file = Some("target".into());
        app.refresh_git_log_async();
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert!(
            app.git_history.error.is_none(),
            "{:?}",
            app.git_history.error
        );
        app
    }

    #[test]
    fn file_history_keeps_both_changed_branches_and_follows_an_unchanged_merge_parent() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let base = commit(&repo, "base", Some("0"), &[]);
        let skip = commit(&repo, "unrelated", Some("0"), &[base]);
        let left = commit(&repo, "left", Some("1"), &[skip]);
        let right = commit(&repo, "right", Some("2"), &[base]);
        let merged = commit(&repo, "merged", Some("3"), &[left, right]);
        let app = history(&repo, merged);
        assert_eq!(app.git_log.len(), 4);
        assert_eq!(app.git_log[0].graph, "●─╮");
        assert_eq!(app.git_log[3].message, "base");
        assert!(app.git_log.iter().any(|row| row.message == "left"));
        assert!(app.git_log.iter().any(|row| row.message == "right"));
        let kept = commit(&repo, "kept right", Some("2"), &[left, right]);
        let app = history(&repo, kept);
        assert_eq!(
            app.git_log
                .iter()
                .map(|row| row.message.as_str())
                .collect::<Vec<_>>(),
            ["right", "base"]
        );
    }

    #[test]
    fn file_history_pages_count_only_matching_changes_and_include_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let mut head = commit(&repo, "create", Some("first"), &[]);
        for i in 1..PAGE_SIZE {
            head = commit(&repo, "edit", Some(&i.to_string()), &[head]);
        }
        head = commit(&repo, "delete", None, &[head]);
        head = commit(&repo, "unrelated", None, &[head]);
        let mut app = history(&repo, head);
        assert_eq!(app.git_log.len(), PAGE_SIZE);
        assert_eq!(app.git_log[0].message, "delete");
        assert!(app.git_history.has_more);
        app.load_more_git_history();
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert_eq!(app.git_log.len(), PAGE_SIZE + 1);
        assert_eq!(app.git_log[PAGE_SIZE].message, "create");
        assert!(!app.git_history.has_more);
    }
}
