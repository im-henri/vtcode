//! Demand-driven Git history. A sleeping worker retains its revwalk between
//! pages, avoiding both eager history loading and repeated offset scans.
use std::{path::PathBuf, sync::mpsc};

#[path = "git_file_history.rs"]
mod file;

use crate::{
    app::{App, GitCommitInfo, GitCommitReference},
    background::{BackgroundResult, CancellationToken},
};

pub(crate) const PAGE_SIZE: usize = 200;
const PREFETCH_ROWS: usize = 20;

/// Match a single destination consistently in staged changes, blame and history.
/// Call only when the parent tree has no entry at this path.
pub(crate) fn rename_source(
    mut changes: git2::Diff<'_>,
    path: &std::path::Path,
) -> Result<Option<PathBuf>, git2::Error> {
    changes.find_similar(Some(git2::DiffFindOptions::new().renames(true)))?;
    Ok(changes
        .deltas()
        .find(|delta| {
            delta.status() == git2::Delta::Renamed && delta.new_file().path() == Some(path)
        })
        .and_then(|delta| delta.old_file().path().map(ToOwned::to_owned)))
}

/// Stable lanes do not shift when a branch ends. Connections are prepared once
/// on the worker and continue across page boundaries.
#[derive(Default)]
struct GraphLanes(Vec<Option<git2::Oid>>);

impl GraphLanes {
    fn row(&mut self, id: git2::Oid, parents: impl Iterator<Item = git2::Oid>) -> String {
        let lane = self
            .0
            .iter()
            .position(|entry| *entry == Some(id))
            .unwrap_or_else(|| {
                if let Some(index) = self.0.iter().position(Option::is_none) {
                    index
                } else {
                    self.0.push(None);
                    self.0.len() - 1
                }
            });
        let before = self.0.clone();
        self.0[lane] = None;
        let mut targets = Vec::new();
        // Skipping unrelated file changes can bring two lanes to the same
        // ancestor. Join them on its row instead of leaving a dangling lane.
        for (index, entry) in self.0.iter_mut().enumerate().skip(lane + 1) {
            if *entry == Some(id) {
                *entry = None;
                targets.push(index);
            }
        }
        for parent in parents {
            let target = self
                .0
                .iter()
                .position(|entry| *entry == Some(parent))
                .unwrap_or_else(|| {
                    let index = if targets.is_empty() && self.0[lane].is_none() {
                        lane
                    } else if let Some(index) = self.0.iter().position(Option::is_none) {
                        index
                    } else {
                        self.0.push(None);
                        self.0.len() - 1
                    };
                    self.0[index] = Some(parent);
                    index
                });
            targets.push(target);
        }
        // Bitmask: up=1, down=2, left=4, right=8.
        let mut cells = vec![0u8; before.len().max(self.0.len()) * 2 - 1];
        for (index, entry) in before.iter().enumerate() {
            if entry.is_some() {
                cells[index * 2] |= 1;
            }
        }
        for (index, entry) in self.0.iter().enumerate() {
            if entry.is_some() {
                cells[index * 2] |= 2;
            }
        }
        for target in targets {
            let (start, end) = (lane.min(target) * 2, lane.max(target) * 2);
            for position in start..end {
                cells[position] |= 8;
                cells[position + 1] |= 4;
            }
        }
        let row = cells
            .into_iter()
            .enumerate()
            .map(|(index, bits)| {
                if index == lane * 2 {
                    return '●';
                }
                match bits {
                    1..=3 => '│',
                    4 | 8 | 12 => '─',
                    5 => '╯',
                    6 => '╮',
                    9 => '╰',
                    10 => '╭',
                    7 => '┤',
                    11 => '├',
                    13 => '┴',
                    14 => '┬',
                    15 => '┼',
                    _ => ' ',
                }
            })
            .collect();
        while self.0.last().is_some_and(Option::is_none) {
            self.0.pop();
        }
        row
    }
}

#[derive(Default)]
pub(crate) struct GitHistory {
    /// Repository-relative path in the workspace's native or SSH view.
    pub file: Option<PathBuf>,
    pub generation: u64,
    pub has_more: bool,
    pub error: Option<String>,
    control: Option<HistoryControl>,
    paused: bool,
    replace_on_resume: bool,
}

struct HistoryControl {
    requests: mpsc::Sender<()>,
    cancel: CancellationToken,
    remote: Option<crate::remote::history::Handle>,
}

impl Drop for HistoryControl {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(remote) = &self.remote {
            remote.close();
        }
    }
}

pub(crate) struct HistoryPage {
    pub root: PathBuf,
    pub generation: u64,
    pub offset: usize,
    pub result: Result<(Vec<GitCommitInfo>, bool), String>,
}

impl HistoryPage {
    pub(crate) fn publish(self, sender: &crate::background::BackgroundResultSender) -> bool {
        sender.send(BackgroundResult::GitLogPage(self)).is_ok()
    }
}

fn serve_history(
    root: PathBuf,
    file: Option<PathBuf>,
    generation: u64,
    requests: mpsc::Receiver<()>,
    cancel: CancellationToken,
    sender: crate::background::BackgroundResultSender,
    log: crate::remote::diagnostics::Log,
) {
    let view_root = root.clone();
    let mut operation = Some(crate::git_output::native(&log, "Read history", &root));
    stream_history(root, file, requests, cancel, move |offset, result| {
        if let Some(operation) = operation.take() {
            operation.result(&result, |(commits, more)| {
                format!("{} commits; more={more}", commits.len())
            });
        }
        HistoryPage {
            root: view_root.clone(),
            generation,
            offset,
            result,
        }
        .publish(&sender)
    });
}

pub(crate) fn stream_history(
    root: PathBuf,
    file: Option<PathBuf>,
    requests: mpsc::Receiver<()>,
    cancel: CancellationToken,
    mut publish: impl FnMut(usize, Result<(Vec<GitCommitInfo>, bool), String>) -> bool,
) {
    // Do not traverse/open repository metadata until the first page is wanted.
    if requests.recv().is_err() || cancel.is_cancelled() {
        return;
    }
    let mut offset = 0;
    let result = (|| -> Result<(), git2::Error> {
        let canonical = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let repo = git2::Repository::open(canonical)?;
        let mut refs: rustc_hash::FxHashMap<git2::Oid, Vec<GitCommitReference>> =
            Default::default();
        if let Ok(references) = repo.references() {
            for reference in references.flatten() {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                if let Some((id, reference)) = GitCommitReference::from_git_ref(&reference) {
                    refs.entry(id).or_default().push(reference);
                }
            }
        }
        for labels in refs.values_mut() {
            labels.sort_unstable_by(|a, b| {
                (a.tag_name().is_some(), a.remote, &a.name).cmp(&(
                    b.tag_name().is_some(),
                    b.remote,
                    &b.name,
                ))
            });
        }
        let mut walk = repo.revwalk()?;
        walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)?;
        let head = match repo.head() {
            Ok(head) => head.peel_to_commit()?.id(),
            Err(error)
                if matches!(
                    error.code(),
                    git2::ErrorCode::UnbornBranch | git2::ErrorCode::NotFound
                ) =>
            {
                // A revwalk with no starting commit may try HEAD again
                // on next(); finish an unborn branch explicitly instead.
                publish(0, Ok((Vec::new(), false)));
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        walk.push(head)?;
        let mut file_history = file
            .map(|path| file::FileHistory::new(&repo, head, path))
            .transpose()?;
        let mut walk = walk.peekable();
        let mut lanes = GraphLanes::default();
        let mut first = true;
        while (std::mem::take(&mut first) || requests.recv().is_ok()) && !cancel.is_cancelled() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs() as i64);
            let mut commits = Vec::with_capacity(PAGE_SIZE);
            let mut scanned = 0;
            while commits.len() < PAGE_SIZE {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                // Return early for sparse files rather than waiting for 200
                // matches across the entire repository before showing any.
                if file_history
                    .as_ref()
                    .is_some_and(file::FileHistory::finished)
                    || (scanned >= PAGE_SIZE * 2 && !commits.is_empty())
                {
                    break;
                }
                let Some(oid) = walk.next() else {
                    break;
                };
                scanned += 1;
                let oid = oid?;
                let commit = repo.find_commit(oid)?;
                let (graph, file_path) = if let Some(history) = &mut file_history {
                    let Some((graph, path)) = history.row(&repo, &commit, &mut lanes)? else {
                        continue;
                    };
                    (graph, Some(path))
                } else {
                    (lanes.row(oid, commit.parent_ids()), None)
                };
                let full_hash = oid.to_string();
                commits.push(GitCommitInfo {
                    graph,
                    file_path,
                    hash: full_hash[..7].to_owned(),
                    full_hash,
                    message: commit.summary().unwrap_or("").to_owned(),
                    author: commit.author().name().unwrap_or("").to_owned(),
                    time_ago: App::format_time_ago(now, commit.time().seconds()),
                    branches: refs.get(&oid).cloned().unwrap_or_default(),
                });
            }
            let has_more = !file_history
                .as_ref()
                .is_some_and(file::FileHistory::finished)
                && walk.peek().is_some();
            let count = commits.len();
            if cancel.is_cancelled() || !publish(offset, Ok((commits, has_more))) {
                return Ok(());
            }
            offset += count;
            if !has_more {
                break;
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        if !cancel.is_cancelled() {
            publish(offset, Err(error.to_string()));
        }
    }
}

impl App {
    pub(crate) fn show_file_history(&mut self, path: PathBuf) {
        if !self.has_open_folder() || !self.source_control_enabled {
            self.notify("Open a folder and enable Source Control to view file history.");
            return;
        }
        // A nested repository may still be discovered after the first status
        // snapshot. Wait for discovery instead of querying the wrong HEAD.
        if !self.repositories.discovered {
            if !self.bg_git_status_running {
                self.refresh_source_control_async();
            }
            self.repositories.pending_history_file = Some(path);
            return;
        }
        let Some((root, file)) = self.history_file_location(&path) else {
            self.notify("This file is outside the workspace's Git repositories.");
            return;
        };
        if self.repositories.active.as_ref() != Some(&root) {
            self.select_source_control_repository(&root);
            if self.repositories.active.as_ref() != Some(&root) {
                self.notify("Open this file's repository in Source Control to view its history.");
                return;
            }
        }
        self.clear_git_history();
        self.git_history.file = Some(file);
        self.repositories.expanded = true;
        self.source_control_input_mode = false;
        if self.in_review_mode() {
            self.select_review_view(crate::app_review_mode::ReviewView::History);
        } else {
            self.sc_graph_collapsed = false;
            if self.source_control_sidebar_visible() || self.source_control_tab_active() {
                self.focus_source_control_surface();
            } else {
                self.toggle_source_control_view();
            }
        }
        self.sc_graph_focused = true;
        if !self.bg_git_log_running {
            self.refresh_git_log_async();
        }
    }

    pub(crate) fn show_repository_history(&mut self) {
        self.clear_git_history();
        self.refresh_git_log_async();
    }

    fn invalidate_git_history(&mut self) {
        self.git_history.control = None;
        self.git_history.generation = self.git_history.generation.wrapping_add(1);
        self.git_history.has_more = false;
        self.git_history.error = None;
        self.git_history.paused = false;
        self.bg_git_log_running = false;
    }

    pub(crate) fn suspend_remote_git_history(&mut self) -> bool {
        let was_requested = self.git_history.control.is_some() || self.git_history.paused;
        self.invalidate_git_history();
        was_requested
    }

    pub(crate) fn pause_remote_git_history(&mut self) {
        if self.remote_workspace.is_none() || self.git_history.control.take().is_none() {
            return;
        }
        // Keep the pages already accepted and ignore late replies from the
        // released cursor.
        self.git_history.generation = self.git_history.generation.wrapping_add(1);
        self.git_history.paused = true;
        self.bg_git_log_running = false;
    }

    pub(crate) fn resume_visible_git_history(&mut self) {
        if self.git_history.paused && self.git_log.is_empty() {
            self.load_more_git_history();
        }
    }

    pub(crate) fn clear_git_history(&mut self) {
        self.invalidate_git_history();
        self.git_history.file = None;
        self.git_log.clear();
        self.git_log_scroll = 0;
        self.git_log_selected = 0;
    }

    pub(crate) fn refresh_git_log_async(&mut self) {
        if !self.source_control_enabled {
            return;
        }
        if self.repositories.discovered && self.repositories.active.is_none() {
            return;
        }
        if self.defer_git_work(crate::app_workspaces::GitWork::History) {
            return;
        }
        self.invalidate_git_history();
        self.git_history.replace_on_resume = true;
        self.start_git_history(None);
    }

    fn start_git_history(&mut self, cached: Option<crate::remote::history::CachedHistory>) {
        let root = self.source_control_root().to_owned();
        let file = self.git_history.file.clone();
        let generation = self.git_history.generation;
        let remote = match self
            .remote_workspace
            .as_ref()
            .map(|remote| crate::remote::history::Stream::register(remote, &root, file.as_deref()))
            .transpose()
        {
            Ok(remote) => remote,
            Err(error) => {
                let target = self.display_path(&root);
                self.git_output()
                    .operation("remote Git", "Read history", &target)
                    .error(&error);
                self.set_git_history_error(error.to_string());
                return;
            }
        };
        let (requests, receiver) = mpsc::channel();
        let cancel = CancellationToken::new();
        self.git_history.control = Some(HistoryControl {
            requests,
            cancel: cancel.clone(),
            remote: remote.as_ref().map(|stream| stream.handle.clone()),
        });
        self.git_history.has_more = true;
        let sender = self.background.sender.clone();
        let log = self.git_output();
        // This worker sleeps on its request channel between pages, so it must
        // not occupy the shared pool or keep the editor's idle loop awake.
        self.background
            .spawn_untracked("git-history", move || match remote {
                Some(stream) => stream.serve(
                    crate::remote::history::Read {
                        root,
                        generation,
                        cached,
                        requests: receiver,
                        cancel,
                    },
                    sender,
                    log,
                ),
                None => serve_history(root, file, generation, receiver, cancel, sender, log),
            });
        self.load_more_git_history();
    }

    pub(crate) fn load_more_git_history(&mut self) {
        if self.bg_git_log_running || !self.git_history.has_more {
            return;
        }
        if !self.workspace_is_displayed() {
            self.defer_git_work(crate::app_workspaces::GitWork::MoreHistory);
            return;
        }
        if self.git_history.paused {
            if self
                .remote_workspace
                .as_ref()
                .is_some_and(|remote| !remote.client.connected())
            {
                return;
            }
            self.git_history.paused = false;
            let cached = if self.git_history.replace_on_resume {
                None
            } else {
                crate::remote::history::CachedHistory::from_commits(&self.git_log)
            };
            self.start_git_history(cached);
            return;
        }
        let Some(control) = self.git_history.control.as_ref() else {
            return;
        };
        if control.requests.send(()).is_ok() {
            self.bg_git_log_running = true;
        } else {
            self.set_git_history_error("History loader stopped".into());
        }
    }

    pub(crate) fn prefetch_git_history(&mut self, visible_rows: usize) {
        if self
            .git_log_scroll
            .saturating_add(visible_rows)
            .saturating_add(PREFETCH_ROWS)
            >= self.git_log.len()
        {
            self.load_more_git_history();
        }
    }

    pub(crate) fn git_history_has_footer(&self) -> bool {
        self.git_history.has_more || self.bg_git_log_running || self.git_history.error.is_some()
    }

    pub(crate) fn git_history_waiting_to_resume(&self) -> bool {
        self.git_history.paused
    }

    fn set_git_history_error(&mut self, error: String) {
        let error = crate::remote::diagnostics::plain(error.as_bytes());
        let error = if error.is_empty() {
            "Git history could not be read".into()
        } else {
            error
        };
        self.notify_error(format!("Could not load Git history: {error}"));
        self.git_history.error = Some(error);
        self.git_history.has_more = false;
        self.git_history.replace_on_resume = false;
        self.git_history.control = None;
    }

    pub(crate) fn apply_git_history_page(&mut self, page: HistoryPage) -> bool {
        if page.root != self.source_control_root() || page.generation != self.git_history.generation
        {
            return false;
        }
        if page.offset != 0 && page.offset != self.git_log.len() {
            return false;
        }
        self.bg_git_log_running = false;
        self.git_history.replace_on_resume = false;
        match page.result {
            Ok((commits, has_more)) => {
                if page.offset == 0 {
                    self.git_log = commits;
                    self.git_log_scroll = self
                        .git_log_scroll
                        .min(self.git_log.len().saturating_sub(1));
                    self.git_log_selected = self
                        .git_log_selected
                        .min(self.git_log.len().saturating_sub(1));
                } else {
                    self.git_log.extend(commits);
                }
                self.git_history.has_more = has_more;
                self.git_history.error = None;
                if !has_more {
                    self.git_history.control = None;
                }
            }
            Err(error) => self.set_git_history_error(error),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn graph_lanes_connect_merges_and_keep_other_lanes_stable() {
        let id = |n| git2::Oid::from_str(&format!("{n:040x}")).unwrap();
        let mut lanes = GraphLanes::default();
        assert_eq!(lanes.row(id(5), [id(4), id(3)].into_iter()), "●─╮");
        assert_eq!(lanes.row(id(4), [id(2)].into_iter()), "● │");
        assert_eq!(lanes.row(id(3), [id(2)].into_iter()), "├─●");
        assert_eq!(lanes.row(id(2), [id(1)].into_iter()), "●");
        assert_eq!(lanes.row(id(1), [].into_iter()), "●");
        assert!(lanes.0.is_empty());
    }

    fn history_repo(count: usize) -> (PathBuf, Vec<String>) {
        let root = std::env::temp_dir().join(format!(
            "vtcode-history-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let repo = git2::Repository::init(&root).unwrap();
        let tree_id = repo.index().unwrap().write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let head = repo
            .find_reference("HEAD")
            .unwrap()
            .symbolic_target()
            .unwrap()
            .to_owned();
        let mut ids = Vec::new();
        let mut parent = None;
        for index in 0..count {
            let signature = git2::Signature::new(
                "History Test",
                "history@example.com",
                &git2::Time::new(1_700_000_000 + index as i64, 0),
            )
            .unwrap();
            let parents = parent.iter().collect::<Vec<_>>();
            let id = repo
                .commit(
                    None,
                    &signature,
                    &signature,
                    &format!("Commit {index}"),
                    &tree,
                    &parents,
                )
                .unwrap();
            ids.push(id.to_string());
            parent = Some(repo.find_commit(id).unwrap());
        }
        // The graph needs all commits, but no test observes its intermediate
        // HEAD/reflog updates. Publish the completed fixture once.
        if let Some(parent) = parent {
            repo.reference(&head, parent.id(), false, "history fixture")
                .unwrap();
        }
        ids.reverse();
        (root, ids)
    }

    #[test]
    fn history_preserves_branch_kinds_and_resolves_tags_to_commits() {
        let (root, ids) = history_repo(2);
        {
            let repo = git2::Repository::open(&root).unwrap();
            let head = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("origin/main", &head, false).unwrap();
            repo.reference(
                "refs/remotes/origin/main",
                head.id(),
                false,
                "test remote reference",
            )
            .unwrap();
            let head_object = repo.find_object(head.id(), None).unwrap();
            repo.tag_lightweight("origin/main", &head_object, false)
                .unwrap();
            let older = repo
                .find_object(git2::Oid::from_str(&ids[1]).unwrap(), None)
                .unwrap();
            repo.tag("release/v1", &older, &head.author(), "First release", false)
                .unwrap();
            let tree = repo.find_object(head.tree_id(), None).unwrap();
            repo.tag_lightweight("tree", &tree, false).unwrap();
        }
        let mut app = App::new(root.clone());
        app.refresh_git_log_async();
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert_eq!(app.git_log.len(), 2);
        for remote in [false, true] {
            assert!(app.git_log[0].branches.contains(&GitCommitReference {
                name: "origin/main".into(),
                remote
            }));
        }
        let tags = |index: usize| {
            app.git_log[index]
                .branches
                .iter()
                .filter_map(GitCommitReference::tag_name)
                .collect::<Vec<_>>()
        };
        assert_eq!(tags(0), ["origin/main"]);
        assert_eq!(tags(1), ["release/v1"]);
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_loads_all_pages_on_demand_without_duplicates_or_scroll_jumps() {
        // Two complete pages and a one-commit tail cover prefetch, the exact
        // boundaries, and exhaustion without manufacturing unused history.
        let (root, expected) = history_repo(PAGE_SIZE * 2 + 1);
        let mut app = App::new(root.clone());
        app.refresh_git_log_async();
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert_eq!(app.git_log.len(), PAGE_SIZE);
        assert!(app.git_history.has_more);
        assert!(app.git_history.control.is_some());
        app.prefetch_git_history(10);
        assert!(
            !app.bg_git_log_running,
            "top of graph must not load another page"
        );

        app.git_log_scroll = PAGE_SIZE - 25;
        app.git_log_selected = PAGE_SIZE - 20;
        app.prefetch_git_history(10);
        app.prefetch_git_history(10);
        assert!(app.bg_git_log_running);
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert_eq!(app.git_log.len(), PAGE_SIZE * 2);
        assert_eq!(app.git_log_scroll, PAGE_SIZE - 25);
        assert_eq!(app.git_log_selected, PAGE_SIZE - 20);
        app.git_log_scroll = PAGE_SIZE * 2 - 5;
        app.prefetch_git_history(10);
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert_eq!(
            app.git_log
                .iter()
                .map(|commit| commit.full_hash.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(!app.git_history.has_more);
        assert!(app.git_history.control.is_none());
        app.load_more_git_history();
        assert!(!app.bg_git_log_running);
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_pages_include_both_sides_of_a_merge() {
        let (root, mut expected) = history_repo(PAGE_SIZE + 1);
        {
            let repo = git2::Repository::open(&root).unwrap();
            let head = repo.head().unwrap().peel_to_commit().unwrap();
            let tree = head.tree().unwrap();
            let mut side = repo
                .find_commit(git2::Oid::from_str(expected.last().unwrap()).unwrap())
                .unwrap();
            let signature = git2::Signature::now("Test", "test@example.com").unwrap();
            for index in 0..2 {
                let id = repo
                    .commit(
                        None,
                        &signature,
                        &signature,
                        &format!("Side {index}"),
                        &tree,
                        &[&side],
                    )
                    .unwrap();
                expected.push(id.to_string());
                side = repo.find_commit(id).unwrap();
            }
            let merge = repo
                .commit(
                    Some("HEAD"),
                    &signature,
                    &signature,
                    "Merge",
                    &tree,
                    &[&head, &side],
                )
                .unwrap();
            expected.push(merge.to_string());
        }
        let mut app = App::new(root.clone());
        app.refresh_git_log_async();
        loop {
            app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
            if !app.git_history.has_more {
                break;
            }
            app.load_more_git_history();
        }
        let mut actual = app
            .git_log
            .iter()
            .map(|commit| commit.full_hash.clone())
            .collect::<Vec<_>>();
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected);
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refreshed_or_changed_workspaces_reject_stale_history_pages() {
        let (root, _) = history_repo(3);
        let (other, expected) = history_repo(5);
        let mut app = App::new(root.clone());
        app.refresh_git_log_async();
        let old_generation = app.git_history.generation;
        app.refresh_git_log_async();
        assert!(!app.apply_git_history_page(HistoryPage {
            root: root.clone(),
            generation: old_generation,
            offset: 0,
            result: Ok((Vec::new(), false)),
        }));
        assert!(app.bg_git_log_running);
        app.explorer.root = other.clone();
        app.clear_git_history();
        app.refresh_git_log_async();
        assert!(!app.apply_git_history_page(HistoryPage {
            root: root.clone(),
            generation: app.git_history.generation,
            offset: 0,
            result: Ok((Vec::new(), false)),
        }));
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert_eq!(
            app.git_log
                .iter()
                .map(|commit| commit.full_hash.clone())
                .collect::<Vec<_>>(),
            expected
        );
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn empty_history_finishes_without_another_page() {
        let (root, _) = history_repo(0);
        let mut app = App::new(root.clone());
        app.refresh_git_log_async();
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert!(app.git_log.is_empty());
        assert!(!app.git_history.has_more);
        assert!(
            app.git_history.error.is_none(),
            "{:?}",
            app.git_history.error
        );
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exact_page_boundary_does_not_offer_an_empty_extra_page() {
        let (root, _) = history_repo(PAGE_SIZE);
        let mut app = App::new(root.clone());
        app.refresh_git_log_async();
        app.wait_for_background(Duration::from_secs(10), |app| !app.bg_git_log_running);
        assert_eq!(app.git_log.len(), PAGE_SIZE);
        assert!(!app.git_history_has_footer());
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }
}
