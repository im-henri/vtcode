# Remote development over SSH

VTCode can run its UI locally while a headless VTCode on the remote host does the file, Git, search and terminal work. Editing stays responsive over slow connections.

## Connecting

Install VTCode on both machines. The versions can differ, but both need the
same remote protocol, shown in **Help → About**. Run `vtcode --update` on the
server to [update it](updates.md). If `vtcode` is on the remote PATH, connect with `vtcode --remote user@host`. Use an SSH config alias in place
of `user@host` if you have one.

To open a specific project or use an executable outside the remote PATH, provide
the paths on the remote host. VTCode adds `vtcode --headless` automatically.

```sh
vtcode --remote user@host --remote-install-dir /opt/vtcode/bin --remote-folder '~/project'
```

The install directory is the directory containing `vtcode`. Leave it unset to
use the remote PATH. The folder defaults to the remote working directory. VTCode
quotes the paths for a POSIX-style remote shell. Quote paths with spaces or a
leading `~/` on the command line so your local sheI ll passes them through to VTCode.

## Remote Explorer

Open **Remote** in the Activity Bar (or run **View: Open Remote** from `F1`)
to manage saved targets. Choose **+ Add** to open the **Add Remote Target** tab.
Enter a name and SSH host or config alias, then fill in **Project folder** and
**VTCode install directory** as needed. Enter paths directly, including any
spaces. You can switch to other tabs while the setup tab holds your draft.
**Save & Connect** opens the workspace. **Save** keeps the target for later.
SSH authentication appears in a sign-in tab.

Targets open as live workspaces. Your previous folder, open buffers and tools
remain available through the directory title's workspace switcher. Connecting
to an already open target switches to that workspace. The current connection
appears above the target list; **Save Target** also saves a connection opened
using `--remote`.
Use **Close** in that section to close the remote workspace. When no other
workspace is open, VTCode returns to a local editor window.

Search by name, host or folder. Press `Enter` to connect, `F2` to edit, `N` to
add, `Delete` to remove, and `F5` to refresh. Right-click a target or choose
**⋯** for Connect, Edit, Duplicate and Remove. Removing a saved target keeps
its open workspaces connected. Forms support `Tab` / `Shift+Tab`, clipboard
editing, `Ctrl+S` to save, and `Ctrl+Enter` to save and connect. Choose **Cancel**
or close the setup tab to discard the draft.

## Signing in

SSH sign-in opens in a full editor tab. Type at the prompt, then press `Enter`;
SSH deliberately hides password and passphrase characters. `Ctrl+V` pastes
into the prompt. Switch tabs to keep working while it connects, or close the
sign-in tab to cancel. Reconnect sign-in also uses an editor tab.

## Advanced connection options

### Schedulers and shell startup files

With **VTCode settings** selected, open **Advanced connection options** to
configure the scheduler and startup shell.

| Field | Command-line option | Value |
| --- | --- | --- |
| **Remote launch prefix** | `--remote-launch-prefix` | The scheduler submit command and options, such as `submitcmd --queue dev`. VTCode appends the headless command and project folder. |
| **Remote startup shell** | `--remote-shell` | A shell and its command-string flag, such as `bash -ic` for interactive startup files or `bash -lc` for login startup files. This shell runs the whole launch, including the prefix. |

Use both settings when the submit command is defined in your interactive Bash
environment. This runs the equivalent of `bash -ic 'submitcmd --queue dev /opt/vtcode/bin/vtcode --headless -- /work/project'` on the remote host.

```sh
vtcode --remote user@login-host --remote-install-dir /opt/vtcode/bin --remote-folder /work/project --remote-shell 'bash -ic' --remote-launch-prefix 'submitcmd --queue dev'
```

Use the scheduler's attached or interactive mode so the job's input and output
stay connected to SSH. The launch prefix uses remote shell syntax. VTCode quotes
the paths and passes the wrapped command as one argument to the startup shell.

### SSH flags and full commands

**SSH command** (`--ssh-command`) sets the local SSH executable and flags, such
as `ssh -e none -tt -p 2222`. SSH keys, config and the SSH agent work as usual.

Choose **Full remote command** under **Launch mode** to enter a complete launch.
Include `vtcode --headless` and any project folder in that command. Switch to
**VTCode settings** to use the project folder, install directory, scheduler
prefix, or startup shell fields. The form keeps both drafts while you switch and
saves the settings for the selected mode. The local SSH command is available in
either mode. On the CLI, `--remote-command` selects the full command directly.

## Saved targets

Targets are saved in `.vtcode/remote-targets.json` beside the local executable,
shared by all of its workspaces. Keep this file when moving or updating VTCode.
Manual edits take effect after **Refresh**. A blank file opens as an empty list
and the next save writes the catalog. Invalid files show an error while
keeping the last loaded targets visible. Changes to different targets merge;
if the same target changes elsewhere, reload it or save your draft as a copy.

```sh
vtcode --remote-target development
vtcode --remote-target "My server"
```

The flag uses the same SSH command, folder settings, and saved workspaces as
connecting to that target from the Remote sidebar. Use `--remote HOST` and the
options above for an ad hoc connection. Saved state for ad hoc connections is
keyed by the SSH invocation, including the remote command.
Use `F1` for the command palette if its other shortcut is intercepted.

## Clipboard

Over SSH, copying reaches your local clipboard through OSC 52 when your terminal
allows it, including VTCode's built-in terminal. Use your terminal's **Paste**
shortcut for text copied in other applications; VTCode also remembers copied and
pasted text across editor tabs without needing a remote desktop clipboard.

## Terminal latency

When remote terminal input waits more than 200 ms for acknowledgement, the tab
shows a spinner and the cursor becomes the same spinner. Hover over the tab for
an explanation. Both spinners clear on acknowledgement, including at silent
password prompts.

---

[← Back to README](../README.md)
