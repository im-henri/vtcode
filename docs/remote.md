# Remote development over SSH

VTCode can run its UI locally while a headless VTCode on the remote host does the file, Git, search and terminal work. Editing stays responsive over slow connections.

## Connecting

Install VTCode on both machines. The versions can differ, but both need the
same remote protocol, shown in **Help → About**. VTCode offers to update an
older server for you; see [Updating the server](#updating-the-server). If `vtcode` is on the remote PATH, connect with `vtcode --remote user@host`. Use an SSH config alias in place
of `user@host` if you have one.

To open a specific project or use an executable outside the remote PATH, provide
the paths on the remote host. VTCode adds `vtcode --headless` automatically.

```sh
vtcode --remote user@host --remote-install-dir /opt/vtcode/bin --remote-folder '~/project'
```

The install directory is the directory containing `vtcode`. Leave it unset to
use the remote PATH. The folder defaults to the remote working directory. VTCode
quotes the paths for a POSIX-style remote shell. Quote paths with spaces or a
leading `~/` on the command line so your local shell passes them through to VTCode.

## Updating the server

When you connect, the server tells VTCode which version it runs. If it is
older than the one on your computer, a notice asks **Update the server?**. If
the server's version cannot work with yours at all, the connection stops and
offers **Update Server** instead. **Not Now** stops asking about that server
version until you restart VTCode.

The update opens in a tab:

1. VTCode runs `vtcode --update` on the server over a new SSH session. Sign in
   there if SSH asks. The server downloads, checks and installs the latest
   release itself.
2. If that fails, for example because the server cannot reach GitHub, the tab
   offers **Send From This Computer**. VTCode then downloads the release of
   the version you are running, checks its signature, and sends it over SSH.
   The server checks it again, then the new version installs itself in the
   same way as an update.

When the update came from a failed connection, VTCode connects again once it
is done. An open connection keeps the old version until you reconnect.

The update uses the target's SSH command and startup shell, but not its launch
prefix: it runs on the machine you sign in to, not in a scheduler job. It
updates the VTCode in the target's install directory, or the one on the
server's PATH. Sending a release needs `sh`, `base64`, `tar`
and `sha256sum` or `shasum` on the server, which Linux has. It only works for
an install that you own; see [Updates](updates.md#when-vtcode-cannot-update-itself).
`vtcode --update` on the server still works as before.

## Remote Explorer

Open **Remote** in the Activity Bar (or run **View: Open Remote** from `F1`)
to manage saved targets. Choose **+ Add** to open the **Add Remote Target** tab.
Enter a name and SSH host or config alias, then fill in **Project folder** and
**VTCode install directory** as needed. Enter paths directly, including any
spaces. You can switch to other tabs while the setup tab holds your draft.
To open Linux app windows on this desktop, see [Remote apps](#remote-x11-windows).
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

## Remote X11 windows

Run an X11 app on an x86-64 Linux host and use its windows on your Windows
or X11/XWayland Linux desktop.

Enable this only for trusted hosts and apps. Apps on the same display can
observe each other’s input. VTCode builds [Xvfb 21.1.26](../vendor/xvfb/README.md)
from source with the [X.Org security fixes](https://www.x.org/Development/Security/).
After updating the remote VTCode executable, end any existing GUI sessions
and restart the remote service to use the new server.

1. In **Remote**, choose **+** to add an SSH target or **Edit** to change one.
   Enter the target name, SSH host and any project or install paths.
2. Under **Remote apps**, select **Enable remote GUI**. On a small screen,
   the **GUI** arrow beside the title jumps to these settings. Enable
   **Clipboard shortcuts** if you want to copy and paste text between devices.
3. Choose **Save & Connect** and sign in. The **GUI** label in the target list
   indicates a saved preference. **GUI ready** on the current connection
   means the display is available.
4. Choose **Terminal → New Terminal** and run the installed app's command.
   Each window appears on your desktop with **VTCode Remote** in its title.

Saving settings keeps existing connections running with their previous
settings. If the workspace is already open, save the target, close that
workspace in **Remote**, then connect again.

For a one-off connection, run

```sh
vtcode --remote user@host --remote-gui
```

### Window menu

Remote windows open without a local title bar. Rest the pointer on the
middle of a window's top edge to open its menu. A small grip marks the spot
when the window opens and as you get close. Move away, click elsewhere or
press Escape to close it.

| Item | Effect |
| --- | --- |
| Top row | Drag it to move the window, or minimize, maximize or close. |
| **Show title bar** | Turn on the local title bar. It is off by default. VTCode remembers this for each app in `.vtcode/remote-gui.json`. |
| **Always on top** | Keep this window in front of all other windows, even when you click another one. Lasts until you turn it off or close the window. |
| **Full screen** | Cover the whole screen, including the taskbar. |
| **Clipboard shortcuts** | Pause or resume copy and paste between devices for this connection. Shown only if you enabled it when connecting. |
| **Copy screenshot to clipboard** | Take a picture of the window's contents, ready to paste on your computer. |

Without a title bar, drag the window's edges to resize it. Apps that draw
their own title bar, such as Code and Firefox, can also move, resize,
minimize and maximize the local window. This needs an updated VTCode on both
ends, and apps must be started after connecting. Dialogs and windows too
small for the menu keep their title bar.

### Requirements and limits

The application and its libraries must already be on the host. A matching
x86-64 Linux VTCode includes Xvfb, its keyboard maps and core fonts. It needs
no system X server, GPU, extra listening port or internet access. The display
runs where the headless service runs, including inside a scheduler allocation.
A separate job on another node cannot use that display.

New terminals on the same display share a private D-Bus session when
`dbus-daemon` is available. This keeps file pickers in VTCode instead of
sending them to the host's logged-in desktop. VTCode does not start desktop
services on this bus. Apps that require a desktop portal and have no built-in
dialog may not work. Without `dbus-daemon`, X11 apps can still use their
own dialogs.

To reduce network traffic, remote GUI terminals request instant transitions
by default for GTK 3, GTK 4 and apps using KDE's Breeze style. VTCode adds
these defaults to the private session's `XDG_CONFIG_DIRS` and removes them
when the display ends. Personal settings still take precedence. Apps with
their own animation controls may need a separate preference.

On Windows, remote menus, drop-down lists and tooltips appear and disappear
without the zoom and fade that Windows applies to ordinary windows, as
native menus do. That animation is drawn locally and sends no traffic.

When an application publishes an X11 window icon (`_NET_WM_ICON`), VTCode
uses it for the local window and the Windows taskbar. The icon is sent
when the window opens or reconnects and whenever the icon changes. Windows
without an icon use their parent's icon when available or a blue VT mark.

The private display handles X11 requests there. VTCode can reuse matching
rows in the local window when you scroll. It sends changes over the existing
SSH connection and returns keyboard and pointer input. Update both ends
together when the GUI protocol changes. Text and simple graphics are always
exact. Video, and photos on a slow connection, first appear as a compressed
preview. The exact pixels follow as soon as the area stops changing. This
needs an up-to-date VTCode on both ends. Other combinations always send
exact pixels.

VTCode measures the connection and keeps little data queued on it, so that
typing stays responsive while a window repaints. Nothing is sent for a
minimized window until you restore it.

Applications that require GLX, direct GPU access or Wayland may fail to start.
The virtual screen is 3840 × 2160. Its framebuffer uses about 32 MiB on
the remote host. VTCode captures changes in each application window and
reuses pixels already on the client when scrolling. Network traffic depends
on the window contents and what changes. Linux clients need a working local
X desktop with XKB support.

VTCode displays X11 pixels at native resolution. At connection time it
sets the private display's Xft font DPI from the primary monitor. For
example, 150% scaling requests 144 DPI. All windows on that display share
one font DPI. Applications that ignore Xft may need their own zoom setting.

Direct GUI sessions use `ssh -e none -T` by default. VTCode terminals still
have their own PTYs on the remote host. The extra SSH terminal can add
traffic and delay on small inputs. A launch prefix or startup shell keeps
the previous `-tt` default. An explicit `--ssh-command` is always honored.
For a full remote command that requires a terminal, or to reconnect to a
display started with the previous default, use `--ssh-command 'ssh -e none -tt'`.
On Windows, direct GUI connections use a private console for SSH sign-in
and a separate pipe for the protocol. You can still answer SSH prompts in
VTCode without allocating a remote SSH terminal.

### Copy and paste in remote windows

**Clipboard shortcuts** are off by default. Enable them on the target or use
`--remote-gui=clipboard` to transfer up to 1 MiB of text at a time. Both ends
need a version of VTCode that supports manual transfers.

With the remote window focused, use a shortcut supported by the remote app.

| Action | Shortcuts |
| --- | --- |
| Copy selected text to this device | Ctrl+C, Ctrl+Shift+C or Ctrl+Insert |
| Paste text from this device into the remote app | Ctrl+V, Ctrl+Shift+V or Shift+Insert |

Connecting, switching windows and copying in a local app never send clipboard
text to the host. Menu actions and middle-click stay within the remote display.
If you paste while a remote copy is still pending, the remote app uses its own
clipboard so an older local value stays on this device.

Check the text before pasting. A paste shortcut can send the current text to
the host even if the app uses that shortcut for something else.

### Disconnect and reconnect

Close the remote connection to detach. To survive a shell hangup, launch
long-running applications independently of the terminal, for example

```sh
nohup my-app </dev/null >my-app.log 2>&1 &
```

Reconnect with the same launch settings and workspace on the same node.
Only one viewer can attach at a time. The display ends after the last X
client disconnects. Jobs and login policies can also end processes on logout.

To end the display deliberately, save your work first. The following command
disconnects **all** its applications and can discard unsaved changes. Run it
inside a terminal opened on that display.

```sh
"$VTCODE_GUI_EXE" --end-remote-gui
```

Reconnect to start a fresh display. With GUI support off, ordinary SSH
sessions start no display or viewer.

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
