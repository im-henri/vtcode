# Source Control

Built-in Git support: staging, commits, branches, diffs, blame, history, rebases and cherry-picks, for local and SSH workspaces.

## Overview

**Git:** stage, unstage, or discard multiple files; commit, branch, stash, fetch, pull, and push. Source Control's **Show untracked files** choice is saved immediately as a User preference, follows an existing Workspace override, and also updates the change-count badge and Explorer decorations. Configure either scope in **Settings → Source Control → Show Untracked Files**. Review inline or side-by-side diffs, blame, and commit history; hover inline blame for commit details and the full message. **Disable** in Source Control pauses Git integration for the workspace; **Settings → Source Control → Enable Source Control** also supports a User-wide default.

**Commit** and **Amend Commit** run the repository’s commit hooks on the workspace host, including over SSH. Hooks can stage files, edit the message, or reject the commit. If a hook rejects it, VTCode shows the hook’s error and keeps your draft open for another attempt. VTCode honors `core.hooksPath` and runs `post-commit` after success. An amend also passes the old and new commit IDs to `post-rewrite`.

## View one file’s history

Right-click a file in Explorer or Source Control and choose **Show File History**.
You can also right-click an editor or its tab, or run **Git: Show File History**
from the command palette for the active file or the file selected in the sidebar.

The graph shows commits that changed the file on the current branch, following
renames when Git detects them. In Review mode, it opens under **History**.
Select a commit to expand the file’s diff in Commit details. The other files
changed in that commit are still available there.

Hover over the graph header to see the full path. Click **×** in the header or
press `Esc` with the graph focused to return to the full commit graph.

## Open a file from Commit details

Each changed file has three buttons beside the diff arrow. **Current**
opens the working copy, including unsaved edits. **Commit** opens the
selected commit’s version. **Parent** opens the version before
that commit, using the old name after a rename and the first parent for a merge.

Both historical versions open in read-only tabs. A deleted file has no commit
version, and a newly added file has no parent version. Press `Tab` to move
through the available buttons and `Enter` to open the focused version.

## Inspect a line before a commit

In **Blame**, click a line’s annotation to see its commit details. **Open File**
shows the file at that commit. **Open Parent** opens a read-only tab at the
corresponding line in the commit’s immediate parent, following a rename when
Git detects one. For a merge, it uses the first parent.

If the commit added the line, the cursor lands near where it was inserted.
An initial commit shows **No Parent**. If the file itself was added, the tab
explains that the file didn’t exist yet.

## Review mode

Click **Review** next to **Agent Chat**, or press `Ctrl+Shift+R`, to open a single review inspector. Click **Editor** to return to your tabs and splits.

- **Queue** opens the first pending change and shows its hunks with three lines of context. Use **+10 ↓** or **↑ +10** to reveal ten lines from either end of a gap, or **+N common lines** to show all remaining lines in that gap. **Full File** expands the entire comparison. **Changed Lines** restores the three lines of context. A file with staged and unstaged edits has one row and a separate comparison for each version.
- **Mark & Next** or `Ctrl+Enter` marks the displayed comparison and advances to the next pending one. Marks stay with the workspace while VTCode is open. An external write puts the affected worktree comparison back in the queue. Git index and ref changes reset marks so the comparisons can be reviewed again.
- **Mark All** and **Unmark All** below the queue counts apply to every staged and unstaged comparison in the current queue. Expand untracked folders first to include their files. **Unmark All** restarts the review at the first file.
- **Files** lets you browse the workspace. **History** opens the repository's commit graph. Select a commit to inspect its changed files and compare their historical revisions.

Use `Alt+PageUp` and `Alt+PageDown` to move between files. With the sidebar focused, `Tab` and `Shift+Tab` switch sections.

## Repositories

**Repositories:** nested Git projects appear separately in Source Control, with independent changes and commit messages. Repositories above the opened folder require **Open Repository** before their changes are included. Click a repository header to select or collapse it, use **×** to close it, and **Actions → Open Repository…** to reopen a project. Repository visibility is remembered per workspace.

## Smart diff

The default **Smart** diff uses distinctive lines to align revisions, pairs related edits even when lines were inserted nearby, and highlights changes within words. The two ends of a moved block share a number, such as **→1** and **←1**. Hover over either badge to see both line ranges, or click it to jump to the other end. With the cursor on a moved line, the command palette also offers **Go to Other End of Move**. Choose **Classic** in **Settings → Source Control → Diff Algorithm** to use the original Myers diff, or switch from the command palette with **View: Toggle Diff Algorithm (Smart / Classic)**.

## Gutter change previews

Click a colored gutter marker to preview a change. The copy icon beside each
block's **+ / −** controls copies its old lines. Right-click the preview for
copy, select-all, and change actions, including copying a single old line.
**Shift+F10** opens this menu from the keyboard; **Esc** dismisses the menu first.

## Rebase and cherry-pick

In **Source Control → Actions**, choose **Rebase Current Branch…** or
**Cherry-pick Commit…** to start an operation. Enter the base branch or commit;
cherry-picking also uses the selected Graph commit when the Graph is open.
Operations started in the terminal appear in Source Control too, including over
SSH. Resolve each conflict, save the file, and stage its resolution. A **✓**
beside a file in **Merge Changes** shows that its saved text resolution is ready
to stage. The operation card explains any remaining blockers and enables
**Continue Rebase** or **Continue Cherry-pick** when the repository is ready. **Skip Commit…** and
**Abort…** ask for confirmation before discarding resolution changes.

## Tabs and windows

In Source Control, choose **Actions → Open in Editor** to use it as a tab, or
**Open in New Window** to detach it directly. The tab’s toolbar and tab context
menu can move it to another window. Use **Actions → Move to Sidebar** from the
main window to put it back.

## Performance

Filesystem-driven Git updates wait for 600 ms of quiet, with updates about every two seconds during sustained builds. Batches containing only ignored files or hidden untracked files skip worktree status scans. Open files reload promptly, and saves, Git actions, and manual refreshes bypass this delay.

Large-repository status refreshes automatically use the installed Git executable for faster scans, with bundled libgit2 as a fallback when Git is unavailable. Startup shows the repository and current branch first, then its changes while remaining repositories are discovered, including over SSH. Remote status scans use a separate queue so discovery cannot hold up staging or diff requests.

Navigating back to Source Control reuses watched status, with complete revalidation after 30 seconds. Index-only changes update staged files without reloading commit history or branch counts. Repository discovery caches inherited ignore rules using Explorer's matcher and reuses directory listings to avoid redundant Git metadata probes.

---

[← Back to README](../README.md)
