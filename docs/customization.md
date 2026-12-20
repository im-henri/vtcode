# Customization

Settings, keybindings, themes, syntaxes, language servers, formatters and animations.

## Settings and tools

Open **File → Settings…** for preferences. **File → Keyboard Shortcuts…** opens
**Settings → Keyboard Shortcuts**, a one-line-per-command table: double-click a row,
click its key, or press **Enter** to change it; hover a row for **Change**, **Reset**
and **Remove**, or press **Delete** to remove the focused shortcut. Search matches
command names, keys (`ctrl+k`) and `when` conditions.
**Help → Keyboard Shortcut Reference** shows the quick reference.
**View** groups workspace views, panels, editor splits, and common display options;
additional appearance controls are in Settings and the command palette.
Syntax installation and reload are available through **Preferences: Install Syntax
from File** and **Developer: Reload Syntaxes** in the command palette.

- **Settings:** use **User** for defaults and **Workspace** for project overrides; edit through the UI or JSON.
- **File types:** click the status bar language → **Configure File Associations…**, or open **Settings → Files → File Associations**. Map extensions (`*.h`) or filenames (`Jenkinsfile`) to a language globally or per workspace; edit or remove rules in the same dialog. Applies to highlighting, LSP, and formatter selection.
- **Content detection:** files without a recognized name or extension are classified in the background by [Magika](https://github.com/google/magika), using its embedded model and confidence thresholds. Only bounded samples of the open buffer's beginning and end are inspected, including for remote files; detection makes no disk or network requests. Manual language choices and file associations take precedence, and uncertain content stays plain text.
- **Themes:** choose from 39 built-in palettes in **Settings → Workbench → Appearance → Color Theme**, including One Dark Pro, Dracula, GitHub Dark, Tokyo Night, Catppuccin, Nord, Night Owl, Ayu, Rosé Pine, Gruvbox, Cobalt2, Vitesse, Kanagawa, Everforest, and Noctis. All built-ins work offline; see the [full catalog and sources](../themes/SOURCE.md). To add more, run **Preferences: Install Color Theme from File or Link** and paste a [VS Code Themes](https://vscodethemes.com/) link or a local `.vsix` path. Use **Delete…** beside an installed variant (or the Delete key) and confirm to remove it. Bundled themes are protected. Removals persist; reinstalling a pack restores its removed variants.
- **Syntaxes:** run **Preferences: Install Syntax from File** with a local TextMate `.tmLanguage.json` or `.tmLanguage` file. Highlighting reloads automatically; URLs are not accepted. All languages use the same native TextMate tokenizer and VS Code theme rules. Grammar sources live in the root [grammars](../grammars/README.md) directory: `grammars/bundled` is compiled into the executable, and the Rust, Python, and Git folders hold the VS Code overrides. Portable releases also ship these files in `grammars/` beside the executable, but [only load the ones you add or change there](updates.md#custom-grammars).
- **Agents:** install an ACP-compatible agent separately, then run **Agent: Configure Agents** from the command palette.
- **Extensions:** the Extensions sidebar lists the official marketplace ([im-henri/vtcode-extensions](https://github.com/im-henri/vtcode-extensions)) under **MARKETPLACE**. The list loads when you first open the sidebar after launching VTCode. **Install** takes the latest release and **▾** picks another version. Add more marketplaces (GitHub repositories with a `marketplace.json`) with the `extensions.marketplaces` setting. Installed extensions show **↑ vX.Y.Z** when a newer release exists. VTCode checks for updates in the background at launch if the previous check was more than 12 hours ago. Use **Check for updates** in the marketplace or **Extensions: Check for Extension Updates** to check now. Run **Extensions: Update All Extensions** to install the available updates. Any repository link still works through **Extensions: Install Extension from GitHub**. See the [Wasm extension guide](../extension-api/README.md) to build your own.

Marketplace and theme downloads use your operating system’s trusted certificates.
If a managed VPN or proxy causes an untrusted-issuer error, ask your network
administrator to check that its approved CA certificate is in the system trust store.
- **Performance & activity:** pin the live monitor while you work: CPU/memory trends, UI responsiveness, slow calls, worker queues, task timings, and workspace details. Resource sampling runs at most every 10 seconds while visible and the app is focused.

## Clock and date

Open **Settings → Workbench → Layout → Clock Position**. The clock starts
**Off**. Choose **Top right** beside Review and Agent Chat, **Top left** beside
the app logo, or **Bottom left** or **Bottom right** on the status bar.
Turn on **Show Date with Clock** to display `2026-12-14 09:05` instead of `09:05`.
The clock uses local 24-hour time. It hides the date first when space is tight
and disappears when its bar is hidden.

In `settings.json`, set `clockPosition` to `"off"`, `"topLeft"`, `"topRight"`,
`"bottomLeft"` or `"bottomRight"`. Set `clockShowDate` to `true` to include the date.

## Language servers

A [Wasm extension](../extension-api/README.md#language-servers-in-wasm) can
provide a language server directly. Open a matching local or remote file to
start it. In a remote workspace the extension runs on your computer and
VTCode reads the selected sources on the remote host. For RTL Navigator,
you can also open **Browse → Files** and choose a remote folder or file list
before opening a file.
Use Ctrl+click or F12 to follow a definition, Shift+F12 for references, and
Alt+Left to return. Available features depend on the provider. Extensions
can also contribute sidebar views. Each such extension has its own button in
the activity bar, such as **RTL** or **C++**, and its own **View: Show …**
command. Right-click the activity bar to choose which extensions keep a button
(`sidebar.hiddenExtensions` in `settings.json`). Buttons that do not fit are in
the **⌄** menu. Click a tab or press Tab to switch between one extension's views.
Type to filter, including inside folded sections. Press Enter to open a result
or toggle a heading. **Pin** holds a language view while you follow links.
With the sidebar focused and the filter empty, Space toggles the pin.
Right-click in a matching source file for extension commands or view
shortcuts. Right-click a sidebar row or press Shift+F10 for additional
locations, copy actions and view controls. Ctrl+C copies the selected label.
See the [extension menu API](../extension-api/README.md#right-click-actions).

For an external process, install the server and open **Settings → Language Servers →
Manage Servers** or click **LSP** in the status bar. Add its language ID,
executable, file patterns, and arguments. Choose **User** or **Workspace** settings;
the workspace server list overrides the user list.

Use Pyright for Python, clangd for C/C++, or another server supporting LSP over
stdin/stdout. Diagnostics wait for a pause in typing;
adjust **Diagnostic Delay (ms)** in Language Servers settings.

## Formatters

**Formatting is independent of LSP.** The first format request asks for a formatter
per language and remembers the choice. Use **External Command** for tools such as
Black, or **Language Server** for servers such as clangd. External tools must be installed
separately. Change the choice through **Configure Formatter…** in the command
palette or **Settings → Files → Formatters → Configure…**.
External commands can edit a temporary file or return formatted text on stdout.
File mode starts with `{file}` as an argument, includes unsaved edits, and applies
formatting as one undoable change; it writes the original file only on Save.

## Shortcut contexts

In **Settings → Keyboard Shortcuts**, edit a binding and choose **When** to restrict it
to a context. Leave the condition blank to make the binding unconditional.
Different commands can share a key when their conditions differ. Workspace rules
take priority over User rules. Later rules in the same list win when both match.
Conditions use the current focus, including on the second stroke of a chord.

Common conditions include `editorTextFocus`, `editorHasSelection`,
`terminalFocus`, `terminalAltScreen`, `filesExplorerFocus`, `searchInputFocus`,
`searchResultsFocus`, `findInputFocus`, `settingsFocus`, and `chatFocus`.
Use `!`, `&&`, `||`, and parentheses to combine them. You can also compare
values, for example `editorLangId == rust`, `resourceExtname =~ /^\.(log|txt)$/i`,
or `editorTabCount > 1`.

**Ctrl+Shift+T** reopens the last closed tab from the editor or a regular
integrated terminal. Fullscreen terminal applications receive the key by default.
To limit it to the file editor, set its **When** to `editorTextFocus`. The same
override is available in User or Workspace settings JSON.

```json
{
  "keybindings": [
    { "command": "reopen_closed", "when": "editorTextFocus" }
  ]
}
```

Omitting `key` keeps the inherited shortcut. Existing key-only overrides
inherit their condition.

## Animations

**Sliding Tabs** is enabled by default with a **250 ms** duration. Other effects
are off by default; configure them in **Settings → Animations**.
**Sliding Tabs** animates reordered tabs and their displaced neighbors, as well
as the active underline when switching tabs. Repeated reorders continue from
the current motion, and the duration and intensity controls apply to both.
Cursor Smear, Fire Hazard, Whitespace Reveal, and Scope Bubble pause during
multicursor editing. **Cursor Smear** follows navigation when enabled. Check
**Apply cursor smear when typing** to extend it to edits. This is off by default.
**Scope Bubble: Background Fill** adds animated shading
after the scope outline finishes drawing.
**Scope Bubble: Language Rules** lets you choose a parsing style and delimiter
pairs (`{}`, `()`, `[]`) per language, with User and Workspace overrides.
For example, use C++ scopes for a custom syntax or add parentheses to C++.
Cosmetic redraws adapt to rendering speed on slower computers, leaving time
for input; the configured FPS remains the upper limit.

<table>
  <tr>
    <td align="center">
      <strong>Cursor Smear</strong><br>
      <img src="../screenshots/animations/cursor-smear.gif" alt="An elastic cursor ribbon follows quick moves and reversals through Rust code" width="360">
    </td>
    <td align="center">
      <strong>Fire Hazard</strong><br>
      <img src="../screenshots/animations/fire-hazard.gif" alt="Curling flames and rising embers follow the cursor while code and selections remain readable" width="360">
    </td>
  </tr>
  <tr>
    <td align="center">
      <strong>Whitespace Reveal</strong><br>
      <img src="../screenshots/animations/whitespace-reveal.gif" alt="A filled ribbon sweeps across newly inserted indentation" width="360">
    </td>
    <td align="center">
      <strong>Scope Bubble</strong><br>
      <img src="../screenshots/animations/scope-connector.gif" alt="Rounded tracing lines wrap both sides of the active scope through whitespace around its code" width="360">
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <strong>Sliding Tabs</strong><br>
      <img src="../screenshots/animations/sliding-tabs.gif" alt="The active tab underline stretches and settles during quick tab switches" width="360">
    </td>
  </tr>
</table>

---

[← Back to README](../README.md)
