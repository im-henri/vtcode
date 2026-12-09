# Updates

VTCode can update itself on Windows and Linux. It never downloads an update
until you ask, and never restarts by itself.

## Update from VTCode

1. When there is a new version, **↑ Update** appears in the status bar. A
   notice also appears once for each version. To check yourself, run
   **Help → Check for Updates…**. A notice shows the result.
2. Choose **Update**. VTCode downloads the release and checks it while you keep
   working. A notice shows the progress. If you close it, choose the progress
   in the status bar to show it again. An interrupted or cancelled download
   continues where it stopped.
3. Choose **Restart to Update**. VTCode lists what the restart will end, then
   restarts in the same terminal with your folders, tabs and unsaved edits. A
   message then shows the version you are using.

Terminals, agent tasks and SSH connections cannot continue through a restart.
Detached tabs return to the main window.

If you don't restart, a downloaded update is installed when you quit. VTCode
waits if another window is open, if its folder is on a network drive, or if
the update changes the remote protocol. Other open windows keep their version
until you restart them.

Older Linux packages with `-gnu-glibc-2.28` or `-gnu-glibc-2.43` in the
archive name look for that exact target when checking for updates. To switch
to the new package, close VTCode and extract
`vtcode-<version>-x86_64-unknown-linux-portable.tar.gz` into a new folder.
Copy your existing `settings.json` and `.vtcode/` there before launching the
new executable. Subsequent releases update normally.

## Update from the command line

```sh
vtcode --update      # Download, check and install the latest release
vtcode --rollback    # Restore the previous version before startup is confirmed
```

Use `--update` on servers. A headless VTCode never checks for updates.

The editor and `vtcode --update` install the VTCode executable from the release
archive. To install or refresh the optional model, choose **Download VTComplete
Model** in the [GPTComplete menu](gptcomplete.md#gptcomplete). Downloaded models
live in the portable data folder and survive editor updates.

## Settings

**Settings → Workbench → Update Mode** (`"update.mode"`):

| Value | Meaning |
| --- | --- |
| `notify` (default) | Check up to every 12 hours while you use VTCode. Only tell you about updates. |
| `manual` | Check only when you ask. |
| `none` | Turn off updates in VTCode. `vtcode --update` still works. |

To turn off all updates, including `--update` and `--rollback`, set the
`VTCODE_DISABLE_UPDATES` environment variable or put an empty
`updates-disabled` file beside the executable.

A check downloads one small file from VTCode's GitHub releases. It sends
VTCode's version, as every VTCode download does, but no account, token or
usage data. VTCode uses the system's trusted certificates.

## Remote servers

Both ends of an SSH connection need the same remote protocol, but can be
different VTCode versions. **Help → About** shows the protocol. If an update
changes it, VTCode says so and lists your saved servers before it restarts.
When you connect to an older server, VTCode offers to update it, and can send
the release from your computer if the server has no internet access. See
[Updating the server](remote.md#updating-the-server). You can also run
`vtcode --update` on the server. Both only work with an install you own.
Otherwise, ask whoever manages that install.

## Safety

- **Signatures:** every update must be signed by VTCode's offline release key.
  Changed, damaged or older releases are rejected.
- **Trial run:** the new version must start on your system before it replaces
  the current one. This catches missing libraries and blocked programs.
- **One step:** only the executable is replaced. If that fails, your current
  version stays in place.
- **Crashes:** if a new version crashes twice within its first 10 seconds,
  VTCode restores the previous version the next time you start it.
- **Your files:** updates never replace `settings.json` or your data in
  `.vtcode/`. They refresh the readme and license files unless you edited them.

During the first launch, the previous executable is available as
`.vtcode-previous-<version>` (`.exe` on Windows). Run `vtcode --rollback` to restore it.
If VTCode won't start at all, run the backup directly. To make it permanent,
close every VTCode window and rename it to `vtcode` (`vtcode.exe` on Windows).

VTCode removes the backup once the updated editor or headless server has run
for 10 seconds after startup, or exits normally sooner. Closing the loading
screen keeps the backup for the next launch. An older window or server can
keep using its copy until it closes. VTCode retries cleanup on later starts
and leaves executable backups on network drives where other machines may be
using them.

On drives without hard links, such as exFAT, the executable is missing for a
moment during the swap. If the power fails at that moment, rename the backup
in the same way.

Copies of your settings from before the last update are in
`.vtcode/updates/<system>/`. VTCode never restores them automatically, because
newer files could contain newer work.

## When VTCode cannot update itself

VTCode explains why when you check for updates. The usual reasons are:

- It was built from source, or is a preview build.
- You cannot write to its folder, or another user owns it. VTCode never asks
  for administrator rights, and `sudo` does not help if you own the folder.
- You started it through a link to the executable on Windows.
- Its executable has special Linux permissions, which replacing it would
  remove.
- There is no download for your system, such as ARM or musl.
- It is on a network folder without hard links, where replacing the executable
  could break VTCode for someone else.

To update by hand, close VTCode and extract the new release over its folder.
Keep your `settings.json`, which the archive would replace, and `.vtcode/`.

## Custom grammars

Releases include every grammar in the executable. VTCode only loads files from
`grammars/` beside it if you added or changed them. It compares them with that
folder's `manifest.json`, so keep the two together. Grammars in
`.vtcode/syntaxes` always load, so that is the better place for your own.
