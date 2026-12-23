# Folders, workspaces and navigation

How VTCode opens folders, keeps several of them live at once, and helps you find your way around them.

## Opening files and folders

Running `vtcode` without a path reopens the folders that were open when VTCode
last ran on this device, in the same order and with the same folder selected.
Folders that no longer exist are skipped. When none were open, it opens an
empty editor with no folder attached. It never loads the launch directory's
settings or session, scans its Git repository, or starts its file watcher. Use
`vtcode .` to open the current directory explicitly, or choose **Open folder…**
in the empty window.

Connecting over SSH without a folder reopens the folders last open on that
connection, with the same folder selected. This works from the Remote sidebar,
`vtcode --remote HOST`, and `vtcode --remote-target NAME`. The Remote sidebar
keeps any existing folders open. An explicit remote folder opens that folder
directly. The record is `.vtcode/last-workspaces.json` beside vtcode.
Loose files and tools can remain open while folders are added; their window state
is stored separately from folder sessions.

Use **File → Open File…** (also available in the command palette) to browse for
an individual file anywhere. You can also enter an absolute path, a path
relative to the folder shown in the browser, or a `file://` URL. In a headless SSH
session, the browser starts on **Remote**. Choose **Use This Device** to browse
local files. Save writes back to the original file on the device it came from.

Click the directory name at the top and use **Open folders** to switch folders,
or the adjacent **+** to add a folder. **File → Open Folder…** also adds a folder
and selects it; adding an already open folder returns to its live session. Each folder keeps
its unsaved documents, undo history, desks, splits, searches, Git state, terminals,
and agent conversations while another folder is selected. User settings are
shared, and each folder keeps its own Folder settings overrides.

## Background folders and activity

Inactive folders defer Git refreshes, searches, and editor UI
work. Switching back reuses cached state and processes pending changes. Terminals, agents, pending
saves, and background extension tasks keep running locally and over headless SSH.

A badge beside the title counts unread activity from other folders. Open the
picker to see each folder's latest event and whether it is working or needs
attention. Visiting a folder clears its folder badge; terminal and chat
views retain their own unread indicators until viewed. Terminal command completion
uses shell integration (OSC 133/633); terminal process exits are also reported.

## Closing folders

Use **Folders: Close Current Folder…** in the Command Palette or **Close current
folder…** in the directory picker to close a folder. This action appears only when
more than one folder is open. Closing preserves unsaved edits for reopening and stops
that folder's terminals and agents. Quitting applies Save, Discard, or Keep
Unsaved to all open folders. Live processes are retained while switching
within the running instance; closing the application ends them. Over SSH, added
folders are on the same remote host and use the existing headless connection.
Update the local and headless binaries together; multi-folder watcher cleanup
uses SSH protocol 28. Use Quit to exit VTCode when only one folder is open.

## Saved workspaces

**Saved workspaces:** a workspace is a named collection of one or more folders.
Choose **Save workspace…** in the directory picker to save the open folders on
the selected connection. Local folders form their own group.
Use the **Saved workspaces** tab to inspect a workspace, with each folder on its
own line, then choose **Open workspace**. Opening restores those folders and
their starting folder on that connection. Other connections stay open. Matching
open folders keep their files, undo, terminals, and chat. A confirmation lists
folders that will close. Their unsaved edits are preserved for next time and
their terminals and agents stop. Missing folders leave the current folders
open. Each folder restores its latest saved session.
Use **Update from open folders…**, **Rename workspace…**, and **Delete workspace…**
to manage saved workspaces. They persist in the portable `.vtcode/workspace-sets.json`.
Remote workspaces belong to the SSH host or config alias you enter. Changes to
the launch prefix, startup shell, or SSH command keep the same saved workspaces
and folder sessions.

Reopening a closed file during the same workspace session restores its cursor
and scroll position, including when opening it from the explorer or file picker.

## Search

File search and workspace search each remember their last 50 queries per
workspace, including after restarting VTCode. Workspace search also keeps separate
histories for replacement text, paths, and file extensions. Use **↑/↓** in the
Find field or any workspace search field to recall history; **Alt+↑/↓** navigates
workspace search results.

In-file Find and workspace search remember separate Match Case, Whole Word,
Regular Expression, and Preserve Case options. Search shortcuts apply to the
focused search view; the two sets of preferences are also available in Settings.
Each file tab keeps its own Find/Replace fields, matches, and widget width.
Split editors display their Find bars inside their respective panes.
While a workspace search is running, click **■** in the Search header or press
**Escape** with search focused to stop searching and keep the results found so far.
Click **↻** to run the search again.

Workspace search waits 300 ms after typing by default. Change **Search: Debounce
(ms)** in **Settings → Features → Search**, or set
`search.searchOnTypeDebouncePeriod` in JSON. A value of `0` searches immediately.
Enter or **↻** runs a pending search immediately. Per-file Find remains instant.

Configure **Files: Exclude** in **Settings → Files → Exclusions** and
**Search: Exclude** in **Settings → Features → Search**. Both accept glob patterns
in User or Workspace scope. `files.exclude` hides paths in Explorer;
`search.exclude` applies to workspace text search and Quick Open and inherits
every `files.exclude` pattern without listing those inherited patterns in its
control. A `false` entry disables the same inherited or default pattern.

The file defaults are `**/.git`, `**/.svn`, `**/.hg`, `**/.jj`, `**/.DS_Store`,
and `**/Thumbs.db`. Search additionally excludes `**/node_modules`,
`**/bower_components`, and `**/*.code-search`. Settings globs are relative to the
workspace root; sibling conditions such as `{ "when": "$(basename).ts" }` are
supported. To filter Quick Open's recent-file history, use a pattern matching
the absolute path, such as `**/node_modules/**`.

Build output and other hidden files remain searchable unless an explicit pattern
excludes them. `.gitignore`, `.ignore`, parent ignore files, and global Git ignore
rules never filter these searches. The search view's include and exclude fields
further narrow the results. Local and remote SSH workspaces use the same rules.

Click **Split** (⊞ in a narrow sidebar) beside **files to include** or
**files to exclude** to edit paths and file extensions on separate rows.
Enter extensions separated by commas, such as `rs, toml`. The forms `.rs`
and `*.rs` also work. Standalone extension globs move into the extensions
field when you split. A scoped glob like `src/*.rs` stays in the paths field.

With **paths to include** set to `./src` and **file extensions** set to `rs`,
search finds only Rust files under `src`. Exclusions apply when either the
path or the extension matches. Click **Join** (⊟) to return to a single field.
The combined form `./src, ext:rs` keeps the extension restriction in effect.

**Find and navigate:** quick file/symbol search, back/forward history, and find/replace across files. Explorer's **Find by Name…** filters filenames with substring, fuzzy, or regex matching. Right-click a folder to search only that folder and its descendants (or a file to search its containing folder). Edit the **In:** path (Alt+P) and press Enter to change folders; relative and absolute paths are supported. Clear the path or use **Workspace** (Alt+W) to search the workspace. **Find in Folder…** searches file contents.

## Explorer

**Delete files:** larger deletions show preparation, item counts, and a **Cancel** button while the editor stays usable. **File: Cancel Deletion** is also available in the Command Palette. Cancellation stops remaining items; it does not restore items already deleted.

**File Associations** also updates file icons throughout the Explorer, editor tabs,
breadcrumbs, Quick Open, and Source Control. Explicit associations override built-in
file types; for example, associating `*.rs` with C++ uses the C++ language and icon.

**Large files:** a file over 30 MB opens its tab but stays unread, locally and over
SSH, until you choose **Open Anyway**. You can still rename or delete it in the
Explorer. Change the limit with **Ask Before Opening Files Over (MB)** in Settings
(`largeFileConfirmationMb`); `0` never asks.

Large files are sampled for binary data before text loading. In SSH mode these
checks run on the remote node, which returns the binary-file notice when detected.
Binary editor extensions, such as Hex Viewer, remain available through **Open With**.

## Editor and terminal tabs

Each unpinned editor tab has a visible **×** close button beside its label.

Rename terminal tabs by right-clicking a tab and choosing **Rename Terminal…**,
or use **Terminal → Rename Terminal…** or the command palette. Names stay with
the session when moving between the side panel and an editor tab.

Some terminals send the same byte for `Ctrl+H` and `Ctrl+Backspace`. VTCode
prioritizes deletion when they cannot be distinguished; use **Edit → Replace**
or the command palette instead. Extended key reporting keeps both shortcuts distinct.

## Terminal output

In terminal output, right-click a selection to copy it and clear the selection;
right-click without a selection to paste. Mouse-aware terminal applications receive
their own mouse events; hold **Shift** to use local selection and clipboard actions.

## Ctrl+click paths

Hold **Ctrl** over a file path in terminal output to underline it, then
**Ctrl+click** to open the file. Compiler locations such as `src/main.c:12:7`
and `"src/main.c", line 12, column 7` also jump to the reported line and column.
This works in local and SSH terminals. Relative paths follow directory changes
reported by Bash, Zsh, Fish, and PowerShell shell integration.

Use **Ctrl+click** on paths in plain text, log, and Markdown source tabs too.
Relative paths start from the open file's folder. Bare relative paths also try
the workspace root when the target is missing. Line and column references work
in editor tabs as they do in the terminal. This also covers rotated logs and
program output (`.log.1`, `.out`, `.err`), diffs, and common config, data, and
build files such as JSON, YAML, TOML, INI, XML, HTML, CSV, Makefiles, Dockerfiles,
batch files, and Tcl.

**Ctrl+click** the path in a C or C++ include to open the header in local and SSH
workspaces. Quoted includes look in the current file's folder first. Angle-bracket
includes look in the workspace's `include/` directory and root first. Literal file
references in Rust, JavaScript, TypeScript, shell scripts, and CMake work the same
way, without requiring a language server.

Links to websites, mail and phone numbers in Markdown previews and documents always
ask before they open. The dialog shows the full address and its site, and can copy
the link instead. Vim's `gx` asks too.

## Layout

Enable **Dock-Style Tabs** under **Settings → Workbench → Editor Management**
(`"dockStyleTabs": true` in `settings.json`). Tabs use up to 32 columns each at
rest. When there's extra space, **Dock Tab Alignment** defaults to **Center**.
Choose **Left** (`"dockTabAlignment": "left"`) to start the tabs immediately
after the sidebar and desk controls. In either alignment, a hovered tab
expands to both sides when space permits. With **Left**, earlier tabs can
briefly shorten to make room. Both alignments behave the same once the bar fills.

Hover to expand a title, softly highlight nearby tabs, and animate the hovered
tab's lower edge. Scroll arrows appear when the tabs no longer fit at their
compact width. Similar filenames keep their distinguishing text as the tabs resize.
Pause on a tab to see its full title and path in a tooltip. Clipped titles show
the tooltip sooner. Dock-Style Tabs are off by default.

**View → Auto-hide Sidebar** hides the sidebar until you move the pointer to
its edge or the vertical Activity Bar in Left mode. Moving away after clicking
the sidebar hides it and returns focus to the editor. Menus and active drags keep
the sidebar in place.
This is off by default and can also be changed in **Settings → Workbench → Layout**
with **Auto-hide Sidebar** (`sidebarAutoHide` in `settings.json`).
Use the double-arrow button at the start of the editor tab strip to toggle
auto-hide. The button highlights when auto-hide is on.
**Auto-hide Sidebar Animation** is on by default and makes the sidebar slide
in and out when auto-hide is enabled. Use **Auto-hide Sidebar Animation Duration**
to change the default 180 ms transition (`sidebarAutoHideAnimation` and
`sidebarAutoHideAnimationDurationMs` in `settings.json`).

The Activity Bar uses its own row above the sidebar contents by default. The
editor tabs start alongside it directly below the menu. Hover an icon to see its
name, or use the dropdown for icons that do not fit. Switch with **View → Move
Activity Bar to Left** or use **Activity Bar Position** under **Settings → Workbench → Layout**
(`"activityBarPosition": "top"` or `"activityBarPosition": "left"` in `settings.json`).
In Top mode, the panel icon before **New Desk** or the desk picker hides and reopens
the sidebar. **View → Sidebar** (`Ctrl+B`) works in either layout.

### Undock the sidebar

**View → Undock Sidebar into New Window** moves the whole sidebar into a window of
its own, for example on another monitor.
The `⧉` button at the end of the Activity Bar does the same.
The window has the Activity Bar and every view: Explorer, Search, Source Control,
Remote, Extensions and extension views.

The editor then uses the full width of the main window, which no longer shows the
buttons for hiding the sidebar and for auto-hide. Files, diffs and search results
opened from the sidebar appear in the main window, and you can drag a file from the
Explorer onto it. Pickers and large dialogs also open there. `Ctrl+B` moves the
keyboard focus between the sidebar and the editor.

To dock the sidebar again, click `↙` at the top right of its window, close that
window, or choose **View → Dock Sidebar**. The sidebar is docked when VTCode starts.

Undocking needs a desktop terminal, like detached tabs do.

## Detached tabs

On Windows Terminal and X11 desktops, drag an editor tab outside its terminal
window to open it in a separate terminal. Drop another tab onto that window to
add it, or drag a tab onto the main window to return it. You can open as many
detached windows as your desktop can host.

Detached windows show the tab strip and editor panes. They share the same
workspace, so unsaved edits, undo history, and terminal sessions travel with
their tabs. Closing a detached terminal returns its tabs to the main window.

Right-click a tab and choose **Move to New Window** or **Move to Window…**.
Both commands are also in the Command Palette. Use these commands on Wayland
or in terminals that report mouse coordinates only within their own viewport.

---

[← Back to README](../README.md)
