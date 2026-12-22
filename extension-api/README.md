# VTCode extension API

VTCode runs `wasm32-unknown-unknown` extensions with the `vtcode` host imports.
API version `3` adds in-process language providers and custom sidebar views.
The host also accepts versions `1` and `2`. This SDK exposes `API_VERSION = "3"`.

Locally developed extensions can omit `repository` until their GitHub repository
exists. A nonempty repository must still be a valid GitHub repository root.
Release packages always require a repository matching their download source.
Extension setting writes are serialized across workers and atomically replace the
settings file. An unreadable or malformed existing file is preserved and saving
returns an error, allowing the guest to offer an export instead of losing data.

Host calls are available when compiling for `wasm32`. Shared editor data types
also compile natively, so extension logic can be unit-tested without linking
the editor's Wasm host imports into a native test executable.

## Language servers in Wasm

API 3 runs a language provider inside a dedicated instance of the extension's
`main` module. This is separate from the existing `lsp` manifest entry for a
stdio process. Select one per extension. For example, a local extension can
use this `extension.json`:

```json
{
  "id": "sample.notes",
  "name": "Notes",
  "version": "0.1.0",
  "main": "notes.wasm",
  "apiVersion": "3",
  "languageServer": {
    "language": "notes",
    "filePatterns": ["*.notes"],
    "workspaceFiles": false
  },
  "sidebarViews": [{ "id": "summary", "title": "Notes" }]
}
```

The `language` key identifies the server. Explicit user configurations take
precedence. The worker starts on the first matching local file when language
servers are enabled. Reloading or disabling the extension replaces or stops the
worker. Remote workspaces continue to use their configured servers.

Implement `language::LanguageServer` in a `cdylib` with the SDK and `serde_json`:

```rust
use serde_json::{Value, json};
use std::collections::HashMap;
use vtcode_extension_api::language::{LanguageServer, Update};

#[unsafe(no_mangle)]
pub extern "C" fn vtcode_activate() -> i32 { 0 }

#[derive(Default)]
struct Notes(HashMap<String, String>);

vtcode_extension_api::language_server!(Notes);

impl LanguageServer for Notes {
    fn update(&mut self, update: Update, text: &str) {
        update.apply(self.0.entry(update.uri.clone()).or_default(), text);
    }

    fn request(&mut self, method: &str, params: &Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        match method {
            "initialize" => json!({"capabilities":{"textDocumentSync":2,"hoverProvider":true}}),
            "textDocument/didClose" => { self.0.remove(uri); Value::Null }
            "textDocument/hover" => json!({"contents":format!("{} notes files", self.0.len())}),
            "vtcode/sidebar" => json!([{"label":"Files","detail":self.0.len().to_string()}]),
            "vtcode/inspect" => json!([{"label":"Line","detail":
                (params["position"]["line"].as_u64().unwrap_or(0)+1).to_string()}]),
            _ => Value::Null,
        }
    }
}
```

### Data flow and limits

- The UI instance runs `vtcode_activate` as usual. The language instance reuses
  compiled code but has separate memory and state. Its only host import is
  `language::fuel_remaining()`. Keep the index in the server struct. Do not
  call UI host functions from this instance.
- On `initialize`, return LSP capabilities for the methods you implement. The
  worker accepts request results and notifications in order. Return the result
  value only. Request IDs, cancellation and LSP decoding belong to VTCode.
  Unrecognized methods and notifications can return null. Unsolicited
  server-to-client requests are unsupported.
- `update` replaces didOpen and didChange. A missing range replaces the whole
  document. Otherwise replace the half-open UTF-8 byte range in the prior
  snapshot. A version is present for live documents. Requests and returned
  locations use standard zero-based LSP **UTF-16** coordinates and file URIs.
  A didClose drops the live snapshot. If indexed, the file can be supplied again
  from disk.
- With `workspaceFiles` enabled, VTCode supplies matching UTF-8 sources under the
  workspace before the first query. It skips hidden entries, symlinks and
  common build/dependency directories. No guest filesystem calls are needed.
  File watcher changes refresh closed sources. Open unsaved snapshots win.
  Navigation results must refer to a supplied file. Discovery is bounded at
  100,000 entries, depth 32, 8,192 files, 32 MiB total and 8 MiB per file.
  A worker has a 256 MiB memory limit and metered calls. Responses are limited
  to 2 MiB. Keep large results bounded.
- Project settings such as `compile_commands.json` can be requested with
  `"configFiles": ["compile_commands.json", "build/compile_commands.json"]`
  in `languageServer`. Entries are paths relative to the workspace root and
  to the selected source folder, at most 16, without wildcards or `..`.
  They may be inside hidden or build folders. Existing files reach `update`
  with `config: true` and no version, before the sources, and again when
  they change. A deleted settings file receives `didClose`. Settings files
  require `workspaceFiles`.
- Every call is metered in fuel, roughly one unit per Wasm instruction.
  Updates and ordinary queries get 250 million plus 900 per byte that may
  need parsing. Workspace queries get 2.5 billion: references, rename,
  implementation, call and type hierarchies, `workspace/symbol`,
  `textDocument/diagnostic`, `vtcode/sidebar` and `vtcode/inspect`.
  `language::fuel_remaining()` reads what is left of the current call.
  Stop widening a search when it runs low and return partial results.
  A query that traps, from running out of fuel or memory or from a panic,
  is answered with an error. VTCode then rebuilds the provider from the
  settings, open documents and workspace files it had sent, up to three
  times per session. A trap during an update still stops the provider.
- Return `"diagnosticProvider": {}` in the capabilities to publish
  diagnostics. VTCode sends `textDocument/diagnostic` for each open document
  after edits pause for 350 ms, the focused document first, and when sources
  or settings change. Return `{"kind": "full", "items": [...]}` with LSP
  diagnostics. Checking yields to new input, so keep it per document.
- In remote workspaces the Wasm worker runs on the client. The headless
  service discovers and reads sources within the remote workspace. It resolves
  list entries with the host's path rules. The guest receives remote file URIs
  and should return those same URIs for navigation.
- A provider with `workspaceFiles` and sidebar views can opt into a native
  source selector by adding `"sourceScope": { "fileListPatterns": ["*.f"] }`
  to `languageServer`. The current source folder and its descendants form
  the initial scope. The header shows the selected folder or list and file
  count. Users can choose a workspace folder, explicitly select a file list,
  or refresh. The host never selects a list by finding its filename.
  Up to eight `*.suffix` patterns are supported. Lists are UTF-8 files of at
  most 1 MiB with one source path per line. All normal workspace access and
  source size limits apply. A chosen folder, a chosen list and list entries
  may be inside hidden or build folders (`.bender`, `build`); a scan below a
  chosen folder still skips them. Links are followed only when they resolve
  inside the workspace, and dotfiles are never sources. Absolute entries and
  typed paths may name the workspace through a link or, on Windows, in other
  letter case; a remote host resolves them against its canonical root. List files are not sent to the language worker
  as source documents. On scope changes the guest receives `didClose` for
  departing sources and updates for incoming ones, including unsaved edits.
  Omitting `sourceScope` preserves workspace-wide indexing. Add
  `"defaultScope": "workspace"` to start from the whole workspace instead
  of the open file's folder, as C and C++ need for headers kept elsewhere;
  users can still narrow it to a folder or list.
- A provider for large workspaces can index on demand: add
  `"onDemand": true` to `sourceScope`. It then never receives a whole folder,
  only the open documents, what they include directly and indirectly, and the
  matching header or source of each. The host follows `#include` lines on the
  machine that has the files, so a remote workspace needs one round trip for
  a whole chain. The guest sees this in `initialize` as
  `params.vtcode.onDemand` and gets:
  - `vtcode/project {uri, settings}`: a project and the URIs of the settings
    files that apply to it. Projects are found by build files such as
    `Makefile`, `CMakeLists.txt` or `compile_commands.json`, then by folder
    layout. A choice in the source picker takes precedence.
  - `Update.project` and `Update.includes` with each source: where it belongs,
    and what its include lines resolve to, each keyed with its opening `"` or
    `<`. `vtcode/links {uri, project, includes}` sends the same for a source
    whose text the guest already has.
  - `compile_commands.json` reduced to its distinct sets of flags, as
    `[{"directory", "arguments", "count"}]`.

  When an answer needs more, return `language::needs(look, words)`, for
  example `needs(Look::Definitions, &["parse_line".into()])`. The host searches
  the text of the project's files for the words, sends the files that match,
  calls `vtcode/searched {look, words, limited}` and repeats the request, at
  most three times. `limited` means the search was cut off. After the last
  try `params.vtcodeFinal` is true: answer with what is there.
  `vtcode/searched {reset: true}` follows changes on disk: forget what was
  searched. Do not ask for locals or for names whose definition is loaded.
  Requests that follow the cursor search only once the cursor rests.
- For VHDL, Verilog and SystemVerilog add `"hdl": true` to `sourceScope`
  instead. It indexes on demand like `onDemand`, but hardware sources rarely
  name each other's files, so `Look::Definitions` finds the modules,
  packages, entities and interfaces of the given names anywhere in the
  workspace, in either letter case, and `Look::Instances` finds the sources
  that seem to instantiate them. One look can carry 512 names and a request
  may repeat ten times, enough to walk down or up a deep design. A folder or
  file list picked by the user is loaded as a whole, up to the size limits.
- Locations returned for definition, declaration, implementation and
  references requests may carry `vtcodeKind` (a row kind, such as `write` or
  `instance`) and `vtcodeLine` (the source line). VTCode lists several
  answers in a picker with these; without them it reads the lines itself.
- Return `{"vtcodeError": "message"}` from a request to refuse it with an
  explanation, for example a rename that could not reach every use.
- Set `"sourceBrowser": true` on the sidebar view that lists indexed files
  to give it a dedicated full-width Files row and native source pickers.
  The host includes `sourceBrowser: true` in its sidebar and inspect requests
  for this view. A manual selection may exclude the active editor file. Build
  this view from the indexed documents even if the request URI is absent.
  A user can select sources before opening a file. The worker starts with
  the chosen sources and receives requests without `textDocument` or
  `position` until an editor is available. Avoid assuming a current file.
  Return an empty array when the index is empty. The host owns the source
  label, count and path dialogs.
- VTCode coalesces shared Rope snapshots between requests, computes changes
  off the UI thread, and skips cancelled queries before entering Wasm.
  Reuse parsed data across requests. Avoid rebuilding a workspace on an edit.
- The SDK macro exports `vtcode_language_reserve(total: i32) -> i32` and
  `vtcode_language_handle(header_len: i32) -> i64`. VTCode writes a JSON
  method/params header followed by raw UTF-8 source bytes for `vtcode/update`
  into the reserved input. The output packs a pointer in the high 32 bits and
  a JSON byte length in the low 32 bits. Zero length means null. The worker
  consumes the response before the next call.

### Extension views in the sidebar

Declare one or more `sidebarViews` with unique IDs. Every extension with
sidebar views gets its own activity bar button, sidebar title and
**View: Show …** command. Views of different extensions never share a tab row,
and each extension keeps its selected view, filter, pin and scroll position
while another one is open.

```json
"sidebar": { "icon": "RTL", "title": "RTL Navigator" }
```

Both fields are optional. `icon` is a symbol or short text of at most three
cells. Text is easier to tell apart when many extensions are installed.
Without it VTCode shortens the extension's name: `RTL Navigator` becomes `RTL`
and `C/C++ Navigator` becomes `C++`. `title` defaults to the extension's name.
Older VTCode releases ignore `sidebar`. Users can right-click the activity bar
to hide a button. Buttons that do not fit move to its **⌄** menu.

Click a tab or press Tab to switch views. Keep view titles short and leave out
the extension's name: the sidebar already shows it. Type to filter, use arrows to select, press Enter to
jump or fold, and press Esc to clear or return to the editor. Click **Pin** or
press Space with an empty filter to hold a language view while navigating.
Unpin to resume updates. Switching tabs clears the pin unless both views
share their navigation trail.

To organize related views, give them a shared `group` and an optional
one-line `description`. Groups and their tabs appear in manifest order.
The primary row remembers the last selected view in each group. Hover a
tab to preview its description. Click the description or type to filter.
In grouped views each search word can match the section, label or detail.
Clearing a search restores the selection and scroll position.
Without groups all views share a single tab row.

```json
"sidebarViews": [
  {"id":"outline","title":"Outline","group":"Browse","description":"Declarations in this file"},
  {"id":"uses","title":"Uses","group":"Explore","description":"Reads and writes","shareTrail":true},
  {"id":"links","title":"Graph","group":"Explore","description":"Follow dependencies","sourceFirst":true,"shareTrail":true}
]
```

Language providers return arrays of `language::Row` for `vtcode/sidebar`
(document outline) and `vtcode/inspect` (cursor detail). Both receive
`view`, `textDocument.uri` and `position`. Only the latter is requested for
cursor movement alone. Set `"inspect": false` on a manifest view that only
depends on the document. VTCode then skips its cursor requests. Hidden or
pinned views skip automatic refreshes. Each result accepts up to 4,096 rows.

Use a short `label`, optional `detail`, and either an LSP `location` or the ID of
an extension-owned `command`. A `section` row starts a collapsible group.
Use `collapsed: true` for long groups. Searching also finds folded entries.
A numeric `meter` from 0 to 100 adds a small bar when the sidebar is wide enough.

```json
[
  { "kind": "section", "label": "Interface", "detail": "12" },
  { "kind": "input", "label": "Inputs", "detail": "9", "meter": 75 },
  { "kind": "output", "label": "Outputs", "detail": "3", "meter": 25 }
]
```

For a source preview in grouped views the host uses the open editor buffer,
including unsaved text. To preview a location in an unopened file, include
`sourceLine` in the serialized row. Send the original line with indentation
and without its line ending. UTF-16 offsets in `location.range` determine the
highlight. The host ignores snippets over 1,024 bytes or containing control
characters other than tabs. Without source text it shows the label and detail.
Previewing a row triggers no file reads or provider requests.

A root `vtcode/inspect` row can offer a direct shortcut to another inspect
view of the same provider. For example, return
`{"label":"2 writes · 1 read","kind":"reference","openView":"uses"}` without
a location, navigation or command. Clicking the row or pressing Enter opens
the target with the same document, position and pin, and clears the target
filter. The host supplies the button caption from the destination title.

### Interactive navigation

A language view can return a row with `navigation` from `vtcode/inspect`.
Click or Enter follows that link within the sidebar. The original source
position stays fixed. An optional `location` remains available via F12 and
the context menu. Opening source pins a navigable view. Explicit links
continue to work while pinned.

Set `"sourceFirst": true` on a view to give source locations consistent
priority. For a row with both a location and navigation, clicking its name
or pressing Enter opens source. The separate **Follow ›** or **‹ Back**
control and Shift+Enter perform the in-panel navigation. Rows with only
navigation still follow on Enter. The branch triangle always expands in place.

```json
[
  { "kind": "focus", "label": "result", "detail": "32b" },
  { "kind": "section", "label": "Inputs", "detail": "1" },
  { "kind": "upstream", "label": "data", "navigation": { "push": "port-7" } }
]
```

The host sends a new `vtcode/inspect` with the original document and position
and a `trail` array of opaque tokens. Treat a missing or empty trail as the
root. Each link adds a nonempty string of up to 512 bytes without control
characters. Return `"navigation": {"back": 2}` to revisit a prior node.
Backspace with an empty filter or the Back button unwinds one step.
Ctrl+Home returns to the root. The host restores the prior selection and
filter and supports 64 steps. Revalidate tokens after updates. The host
never interprets tokens as commands, paths or URLs. A new cursor or document
version starts a fresh trail when following the editor.

To navigate between related tools without losing the current node, set
`"shareTrail": true` on each participating inspect view in the same nonempty
group. The views must belong to the same extension and language provider
and accept the same `trail` and `expanded` tokens. Changing tabs requests
the destination view with the original document and position, preserves
the pin, and restores each tab’s selection and scroll position at that node.
Each provider should revalidate tokens before resolving them.

To expand a branch in place, set a unique `branch` string on an inspect row.
Clicking its disclosure arrow or pressing Right requests the same trail with
the branch key in `expanded`. Return the parent followed by its visible
children at `depth: 1`. Continue in tree order up to depth 6. Left collapses a
branch and clears its descendant keys. Keys must be stable for this cursor
and trail, at most 128 bytes long and free of controls. Up to 12 branches
can be expanded at once. Omit `branch` on leaves. A row can have both a
branch and a navigation link. The host restores open branches on Back.

The host resolves row icons and colors from the active theme at draw time.
Kinds include `focus`, `cycle`, `control`, `history`, `more`, `module`, `instance`, `input`, `output`, `inout`, `connection`,
`signal`, `parameter`, `file`, `function`, `reference`, `code`, `symbol`,
`read`, `write`, `upstream`, `downstream`, `register`, `number`, `clock`,
`info`, `success`, `warning` and `error`. For a styled hover,
return standard LSP Hover `contents` plus an optional `vtcodeRows` array
on the result object. The first twelve rows are shown using `kind`, `label`
and `detail`. Clicking a row with a `location` opens it. Other clients can display `contents`.
For source highlighting, use standard LSP semantic tokens so the active theme
selects the text style.

Ordinary extensions may omit `languageServer` and call
`language::publish_sidebar(id, title, &rows)` from activation, commands or
background callbacks. The ID must match the manifest. These views accept
up to 256 KiB of JSON and use the same keyboard, mouse and theme behavior.

### Right-click actions

In API 3 a Wasm extension can add native actions to the editor menu. Add
`editorContextMenu` to the manifest. Each entry opens one of the extension's
own sidebar views or runs one of its registered commands.

```json
{
  "sidebarViews": [{ "id": "outline", "title": "Notes · Outline" }],
  "editorContextMenu": [
    {
      "title": "Inspect word",
      "filePatterns": ["*.md", "*.txt"],
      "when": "word",
      "action": { "view": "outline" }
    },
    {
      "title": "Collect selection",
      "when": "selection",
      "action": { "command": "notes.collect" }
    }
  ]
}
```

- `when` accepts `always` (default), `word` (a letter, digit, underscore or
  dollar sign at the clicked position) or `selection` (a nonempty selection).
  Right-clicking inside a selection preserves it for commands.
- File patterns match the file name exactly or use `*.suffix`. Matching is
  case-sensitive. Omitting patterns inherits the language server patterns.
  Extensions without either list match all file editors.
- Register commands with `register_command` at activation. The host skips
  unavailable commands. `cursor_position()` reports the clicked zero-based
  line and Unicode scalar column, and the usual selection and active buffer
  APIs are available. Sidebar providers receive the standard UTF-16 position.
  A view shortcut unpins and clears the filter to show the clicked target.
- Opening the menu never invokes Wasm. Dispatch checks the owner and document
  version. The host accepts up to 16 entries per manifest and titles up to
  80 UTF-8 bytes.

For sidebar rows, add up to eight `language::RowAction` values to `actions`.
The native menu offers a jump, copy and other view shortcuts where applicable.
Each extra action has a short title and one `language::Action` payload. Use
`Location` with an LSP location, `Command` with a registered command ID or
`Copy` with text up to 32 KiB. The host prefixes copy titles with “Copy”.
Language providers can target only files supplied by the host. A copy happens
only when the user chooses the item.

```json
{
  "kind": "signal",
  "label": "clock",
  "actions": [
    { "title": "qualified name", "action": { "copy": "top.clock" } },
    { "title": "Inspect timing", "action": { "command": "hdl.timing" } }
  ]
}
```

Right-click a row or press Shift+F10 with the sidebar focused. Ctrl+C copies
the selected label. Left returns to a heading or folds it. Right expands a
heading or goes to its first child. Each tab remembers its filter and folds.

## Page buttons

An optional `buttons` list puts shortcuts to the extension's commands on its
page in the Extensions tab, so users need not find them in the command palette:

```json
"buttons": [
  { "command": "calc.open" },
  { "command": "calc.reset", "title": "Reset" }
]
```

`command` is an id passed to `register_command`; `title` defaults to the title
registered with it. A button appears only while the extension is loaded and has
registered that command.

## Tagged runtime packages

Each extension has a GitHub repository and versioned GitHub releases.
Users choose **Extensions: Install Extension from GitHub**, paste the repository
link, then select a published version. `#tag=v1.2.0` or a GitHub release URL can
select a particular tag. Branches, source-tree links, bare tags without a release
package, and repositories without eligible releases cannot be installed.

The release must have a semantic version tag (such as `v1.2.0`) and an uploaded
asset named **`vtcode-extension.zip`**. GitHub supplies the asset's SHA-256 digest.
Its ZIP root contains `extension.json`, the prebuilt Wasm module, required runtime
assets, and license notices. Source code, Git history, build tools, and vendored
development dependencies stay in the repository. Git is not required to install.

```json
{
  "id": "example.custom-editor",
  "name": "Example Custom Editor",
  "version": "1.2.0",
  "repository": "https://github.com/owner/custom-editor",
  "apiVersion": "2",
  "main": "custom-editor.wasm"
}
```

The tag and manifest version must match; `apiVersion` is independent. Publish a
new version for corrections. An already installed tag cannot be replaced by a
different package. The picker recommends the highest stable semantic version,
labels prereleases, identifies the installed package, and supports deliberate
upgrades and downgrades. There are no automatic updates.

Public releases work without sign-in. For private repositories or authenticated
API access, VTCode uses `GH_TOKEN` / `GITHUB_TOKEN`, or your existing GitHub CLI
sign-in (`gh auth login`). Credential lookup happens only during an explicit
release lookup or download, with a five-second limit for the CLI. Tokens stay
out of URLs, logs, and installation metadata; redirects to asset-storage hosts
do not receive the authorization header.

Downloads stream to temporary disk storage in bounded chunks and are verified
against the selected asset's exact size and SHA-256 before extraction. The host
checks the manifest, repository identity, version, and Wasm host API before an
atomic replacement. Failures preserve the existing installation. Provenance in
`.vtcode-source.json` records the repository, tag, asset ID, and SHA-256.

Packages contain one root manifest. Absolute paths, traversal, links, special
files, case-colliding paths, nested extension manifests, Git metadata, and forged
installation metadata are rejected. Installed build scripts are never executed.
Compressed and unpacked packages are bounded at 256 MiB, with at most 4096 ZIP
entries and 32 MiB per Wasm module, to keep installation resource usage bounded.

The three example extension projects include `package.py`, an explicit
`package-files.json` allowlist, and a Release workflow. Their build commands also
accept `--package <zip-path>`. To publish, update the manifest/Cargo versions,
build and test, then push the matching tag. The workflow creates the GitHub
release and uploads only the listed runtime files. Existing published assets
are left unchanged. Locally built packages can be uploaded to that release too:

```sh
python package.py --tag v1.2.0 --output dist/vtcode-extension.zip
gh release create v1.2.0 dist/vtcode-extension.zip dist/vtcode-extension.zip.sha256 --verify-tag
```

## File-backed editors

`register_file_open_command(id, title, "vcd,fst")` offers a command for the
specified extensions in the file-open chooser, for both text and binary files.
Binary files also offer generic `register_binary_open_command` handlers;
duplicate extension/command pairs appear once.

Use `editor::open_document()` during a command invoked for a file. The workbench
authorizes the command's context path or the active file; a guest cannot request
an arbitrary path. An unsaved text buffer for that file must be saved or
discarded first. IDs are positive, scoped to the extension, and valid while its
runtime remains loaded. Opening the same path reuses its document.

`document_info` reports the path, 64-bit size, dirty/read-only state, and history
availability. `read_document(id, offset, count)` returns up to 1 MiB;
`read_document_into(id, offset, &mut buffer)` fills reusable storage and returns
the byte count without allocating a temporary read buffer. Only that prefix is
valid; buffer contents are unspecified on error. The host validates the whole
requested memory range before reading directly into it. Sequential reads reuse
the file position while retaining external-change checks.
`edit_document(id, offset, deleted, bytes)` replaces a range, preserving undo
history. An empty replacement deletes bytes; inserting at the end is supported.
Offsets must fit a nonnegative signed 64-bit integer. `changed_bytes` returns a
0/1 flag per returned byte, compared with the saved bytes at the same offset.

Use the constants in `editor::action` with `document_action`:

| Action | Behavior |
| --- | --- |
| `UNDO`, `REDO` | Return whether history changed the document |
| `SAVE` | Stream and atomically replace after external-change checks |
| `RELOAD` | Reopen disk content, refusing unsaved edits or an active transaction |
| `AMEND_NEXT_EDIT` | Fold the next edit into the preceding undo step |
| `BEGIN_TRANSACTION` | Start a group of edits without adding intermediate undo steps |
| `COMMIT_TRANSACTION` | Publish the group as one undo step |
| `ROLLBACK_TRANSACTION` | Restore the bytes and history before the group |

Do not nest transactions. Save, Save As, and Keep Unsaved refuse an unfinished
transaction; finish or roll it back first. Undo/redo are unavailable during a
transaction. History retains up to 1000 edit steps. File reads remain lazy, and
file handles referenced by undo snapshots survive atomic saves. If an external
writer mutates one of those files in place, the host reports an error rather
than reading changed bytes into an old snapshot.

Associate the document with a view using `editor::Frame { document: Some(id),
.. }`. The workbench then routes Save As, Save All, close confirmation, and exit
recovery to that document. `dirty` and `path` are host-owned; a guest cannot
forge them. Save failures preserve the open document. Recovery stores the
current bytes and the command which opened it, then invokes that command at the
next startup. Recovery does not persist guest state or undo history.

`editor::document_action(id, editor::action::RELOAD)` reopens a file after an
external writer replaces it. It refuses unsaved edits, active transactions,
and conflicts with an unsaved text editor. Save and reload return `false` on
success; undo/redo return whether the document changed.

## Terminal surfaces and input

The editor::open_text_document(name, text) function opens generated UTF-8 content
in a new unsaved text buffer. The name is a leaf filename, content is limited to
32 MiB, and normal Save As, close confirmation, and text recovery apply. This
does not grant filesystem access. Pending generated buffers share a 32 MiB limit.

The editor::clipboard_limited(max_bytes) function checks the clipboard snapshot
size before allocating. Capture a clipboard command in its input callback:
background task invocations have no input clipboard context.
Use current_view_event_limited(max_bytes) to reject oversized encoded events
before allocating them. Input callbacks receive proportional decoding fuel,
capped at the background task budget.
For paste events, editor::event_text_limited(max_bytes) captures the decoded
text directly. This avoids unescaping a large JSON string under Wasm task fuel.
The snapshot is scoped to the current input callback.

An extension which stages document edits in tasks may export
vtcode_prepare_document_action() -> i32. Before a workbench Save, Save As,
recovery, or discard operation, the host calls this optional barrier with task
fuel. Flush previously accepted input and pending edits, then return zero.
Nonzero results or traps refuse the workbench operation. Ordinary extensions
need not implement this export.

Use editor::set_input_pending(view_id, true) when accepting input into a guest
queue. Clear it when the queue and any source transactions settle or cancel.
The workbench waits before closing a view with staged input, allowing its final
dirty state to participate in close confirmation. This flag does not alter
document bytes or dirty state.

Register a normal view and its key/mouse/scroll handlers, then call
`editor::set_frame(view_id, &frame)`. Frames are structured lines of styled
spans, with a viewport size, optional title, cursor, and document ID. They use
theme roles rather than embedded ANSI escape sequences.

Foreground roles: `text`, `muted`, `accent`, `offset`, `changed`, `warning`,
`error`, `success`, `selection`, `cursor`, and eight distinguishable plot colors
`chart1` through `chart8`. Background roles: `panel`, `header`,
`selection`, `cursor`, `match`, `hover`. Controls use the workbench's own
colors: `button`, `buttonHover`, `buttonPrimary`, `buttonPrimaryHover` and
`input` (text on them defaults to the control's foreground; other foreground
roles still apply). To match panels such as Source Control, draw on `panel`, use
`section` for full-width section headers, `listHover`, `listActive` and
`listInactive` for hovered, focused and otherwise selected rows, and `badge` for
badges. `added` and `removed` are the diff editor's line colors. `gitAdded`,
`gitModified`, `gitDeleted` and `gitRenamed` are status text colors, `border` is
for lines and boxes, and `placeholder` is for hints in empty inputs.
`Span::code(file)` colors a line like code in that file, and `Span::icon(file)`
draws its file icon. They only use the file's name and never open it. Each line
is colored on its own, so text inside a multi-line comment may look like code.
Scrollbars use `scrollbar` for the track and
`scrollbarThumb`, `scrollbarThumbHover`, `scrollbarThumbActive` for the thumb;
draw them as spaces, or use the same names as
text roles for slim `▐` scrollbars. Older hosts render these as the editor background, so keep
a visible label such as brackets if that matters. Unknown roles use the editor defaults. Bold and
underline are supported. The host uses the active theme's colors and clips drawing
to the viewport. Control characters in span text are rejected. Use Unicode
terminal column widths when computing layout.

Chart colors follow the active theme's `charts.*` palette, with cyan and an
additional green from its terminal ANSI palette. Selection, search-match, and
cursor backgrounds also honor their corresponding editor foreground colors.

Register `editor::register_resize_handler` and read JSON through
`current_view_event()`. All rich-view events include `viewId`:

- Keys: `code`, optional `text`, `shift`, `control`, `alt`. Codes include `char`,
  `left`, `right`, `enter`, `escape`, `function`, and `paste`.
- Workbench commands: `code: "command"`, with `text` such as `save`, `undo`,
  `redo`, `copy`, `cut`, `paste`, `find`, `find_replace`, `goto_line`,
  `select_all`, `find_next`, or `find_prev`.
- Bracketed paste: `code: "paste"`, `text` containing the pasted content.
- Pointer: `kind: "down" | "up" | "drag"`, absolute `column`/`row`, relative
  `viewColumn`/`viewRow`, `width`, `height`, and modifier flags. Mouse payloads also
  include `button` (`left` or `middle`) and host-generated `clickCount` (1–3 on
  presses). A repeated press counts only within 400 ms at the same view, viewport,
  position, button and modifiers; dragging resets the sequence. Treat missing
  fields as a single left press for compatibility with older hosts.
- Additional buttons: include `pointerButtons: ["middle"]` in `editor::Frame` to
  route middle presses, drags and releases to the mouse handler. This is optional:
  legacy views retain editor middle-button behavior and older hosts ignore the
  field. Right presses continue to use the context-menu handler.
- Passive pointer: opt in with `editor::register_hover_handler(view_id, export)`.
  That handler receives `kind: "move"` inside the view and `kind: "leave"` when
  the pointer exits, with the same coordinates, size, and modifiers. Relative
  coordinates on leave may be outside the viewport and saturate at zero for
  positions above or to its left. Ordinary mouse handlers keep down/up/drag only.
- Context menus: opt in with `editor::register_context_menu_handler(view_id, export)`.
  A right press inside a rich view sends `kind: "contextMenu"`, `button: "right"`,
  absolute and relative coordinates, viewport size, and modifier flags. The view
  owns rendering and dismissing its menu; this event does not begin pointer
  capture. Without this registration, right-click keeps its workbench behavior.
- Pointer capture: opt in with `editor::enable_pointer_capture(view_id, true)`
  for a rich view. A left press, or an opted-in middle press, captures drags and
  release, including outside its bounds. Mouse payloads include `pointerInside`;
  outside coordinates saturate at zero above/left. A `kind: "cancel"` mouse
  event ends a gesture interrupted by a key, fresh press, view switch, or resize.
  Capture prevents a signal drag from selecting text or activating workbench
  controls when the pointer leaves the view. Views that do not opt in keep
  their existing routing.
  Consecutive captured drags with the same modifiers and inside/outside state
  coalesce to the latest position. Presses, releases, keys, wheel input, and
  view changes remain ordering barriers. Cancel events have zero width/height
  so they cannot overwrite a newer resize.
- Scroll: `direction` (-1 up/left, 1 down/right), `axis` (`vertical` or
  `horizontal`), `control`, `shift`, `alt`, coordinates and viewport size. `ctrl`
  remains an alias for `control` for compatibility with existing extensions.
- Resize: `kind: "resize"`, `width`, `height`.
- Workbench document actions: `code: "documentChanged"`; re-read document info
  and render the resulting state.
- Last tab closed: register `editor::register_close_handler`; `code: "closed"`
  is sent to that handler after the final
  copy of a view closes across editor groups. Save guest session settings and
  release parsed data here; the same view ID may be opened again later.

Tab, explorer-file, and docked-terminal drags remain workbench gestures,
including their release over a rich view. These drops create splits or transfer
tabs without invoking the view's mouse handler.

Input callbacks run on workers. Keystrokes preserve order while a callback is
busy; pending resize events and consecutive hover events are coalesced. Hover
coalescing never crosses a key, click, drag, scroll, or view-change boundary.
An outstanding resize is delivered once per viewport size until the view is
reopened; repainting an older or size-limited frame does not enqueue it again.
Input and due tasks share
the runtime fairly. Worker completion wakes the workbench; callbacks that only
queue work or advance an internal decoder do not redraw an unchanged surface.
Keep callbacks bounded:
the host supplies 10 million Wasm fuel units per UI call and limits guest memory
to 128 MiB. Frames are limited to 2 MiB, 512 lines, and 32768 total spans.

Frames can opt into additional shortcuts with `keyCapture`, for example
`["Ctrl+L", "Ctrl+Enter", "Ctrl+Shift+C", "Alt+1"]`. The host checks up to 32
single-stroke shortcuts using the workbench shortcut syntax. These reach the
view before built-in editor defaults. Explicit configured workbench bindings
keep their priority, and F1, Ctrl+P/W/Tab and Ctrl+Shift+S remain reserved.
The field is optional; older hosts ignore it.

`vtcode_deactivate` receives the background task fuel budget so small persistent
tools can flush their last accepted state on reload/unload. Reload/unload waits
for views with staged input (`set_input_pending`) to settle first.
Clipboard reads are supplied for paste events, and writes return through the
UI thread. The guest has no WASI filesystem, process, or direct network access.
Authenticated requests go through declared services (below).

For incremental work, call `editor::register_task_handler(export, interval_ms)`.
These handlers continue while the terminal is idle or unfocused, unlike
cosmetic tick handlers. Registered background task exports receive 250 million
fuel units per call for bounded decoding/indexing; ordinary callbacks and
cosmetic ticks retain the 10 million limit. A positive interval is clamped to at least 10 ms; zero
unregisters it. Unregister promptly when work finishes or is cancelled. Task
handlers continue until unregistered, including after the last view closes, so
extensions can finish cleanup. Cosmetic tick handlers still require an open
view (or an extension without views).
Task exports return `0` (or have no return value) on success. Input handlers may
also return `1` to indicate that they handled an event; tasks must use `0`.

Check `editor::task_should_yield()` between small units of incremental work.
It returns true after a 6 ms work slice or when fewer than 20 million fuel
units remain, and always returns true outside a registered background task.
Return normally, preserving progress for the next callback. This is cooperative:
the host still enforces the hard fuel limit, and each unit of work must be
bounded. The clock and fuel checks are host-owned; guests need no WASI clock.

## Authenticated services

An extension can use a web service the user signs in to, without ever handling
the credential. VTCode owns the sign-in dialog, the stored credential and every
request. Declare each service in `extension.json`:

```json
"services": [{
  "id": "review",
  "title": "Review server",
  "verify": "/api/me",
  "requests": [
    { "method": "GET", "path": "/api/items/", "query": ["q"] },
    { "method": "PUT", "path": "/api/items/{}/draft" },
    { "method": "POST", "path": "/api/items/{}/publish", "confirm": true }
  ],
  "browse": ["/items/{}"]
}]
```

- `requests` is an allowlist, shown to the user. `{}` matches exactly one path
  segment. Undeclared methods, paths and query names are refused, as are paths
  that a server or proxy could decode differently (`..`, `%2e`, `%25`, `;`, `\`).
  Unknown keys are errors, so a typo cannot silently remove a restriction.
- `confirm` shows the user the exact request and waits for approval every time.
  Use it for anything other people can see or that cannot be undone.
- `verify` is a read-only path that succeeds only with valid credentials. New
  credentials are stored only after it returns status 200.
- `browse` lists pages that may be opened in the browser on the same server.
- **List as little as possible.** Many services can create passwords or keys
  with ordinary requests. Never use a pattern that could match those.

The user enters the server. Extensions and opened folders cannot set or suggest
it. Only HTTPS with system certificate trust works, redirects are refused, and
extensions cannot set headers. Sign-in uses HTTP Basic authentication.

Approval covers the server, the exact Wasm bytes and the exact service
declaration. If the code or declaration changes, `review::account` returns
`NeedsApproval` and requests fail until the user allows it. Only extensions in
the user's own extensions folder can use services, never copies in an opened
folder. Uninstalling an extension signs it out. Credentials are kept in Windows
Credential Manager, or in memory until VTCode closes on other systems.

With the `review` module:

- `account(service)` returns the state. The server and user name are only
  included when it is `Ready`.
- `manage_account(service)` opens VTCode's dialog to sign in, allow a new
  version or sign out. **Never ask for a password or token in your own view.**
- `send(&request)` returns an id. `poll(id)` returns `None` while it runs, then
  the result once. Check from a task handler while requests are running.
  `cancel(id)` forgets a request. One awaiting approval is then never sent.
- HTTP error statuses are ordinary responses, except 401 and redirects, which
  are errors. If the user declines a request, the error is exactly `Cancelled`.
- `open_page(service, path)` opens a declared page.

Background tasks can only send `GET` requests. Changes, dialogs and pages need
a **user action**: a command, a key, mouse or context-menu event in the view, or
a comment edit. The permission ends when that callback returns. Limits are 8
requests at a time, 16 unreleased requests, 240 per minute, 256 KiB per request
body and 8 MiB per response. Requests time out after 45 seconds.

## Review comments

`publish_comments` shows threads beside the code, with their own view for
reading and writing. Each call replaces the previous set, and `None` removes it.
Lines refer to `revision`, a full commit hash. VTCode compares that version with
the open file, so threads follow local edits. If the clone does not have the
commit, lines are approximate and new comments are not offered. Remote folders
are not supported. A set can be 4 MiB, with up to 5000 threads and 20,000
comments. Paths are relative to the repository, and line 0 means the whole file.

`register_event_handler(export)` sets the callback for edits and account
changes. Read it with `event()`. VTCode closes its editor when the event is
delivered, **so if saving fails, keep the text and let the user recover it**.
`AccountChanged` is not a user action: use it to reload or clear data.

`notify(text, failed)` shows a short message labelled with the extension's name.

With `"permissions": ["repository"]`, `repository()` returns the current
commit, branch, message and remotes. Remotes contain only a name, host and path,
because their URLs can include passwords.

VTCode replaces control, invisible and text-reversing characters in comments,
dialogs and notifications. Extensions should do the same in their own views,
since frames containing control characters are refused.

The Gerrit extension is a complete example.

[Hex Editor](https://github.com/im-henri/vtcode-ext-hex-editor) is a complete working
example with native behavior tests. VTCode keeps real-Wasm workbench integration
tests in its main repository.
