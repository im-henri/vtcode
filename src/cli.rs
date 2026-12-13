//! Parse arguments before touching the terminal, workspace, or configuration.
use std::{ffi::OsString, io::Write, path::PathBuf};

/// Hidden: an update runs the new executable with this before using it.
pub(crate) const UPDATE_SELF_TEST: &str = "--update-self-test";
/// Hidden: `--install-over EXECUTABLE MANIFEST ARCHIVE` installs this build
/// over another install. A client runs it on a server that it sent the
/// release to.
pub(crate) const INSTALL_OVER: &str = "--install-over";

pub(crate) const HELP: &str = concat!(
    "VTCode ",
    env!("CARGO_PKG_VERSION"),
    " - native terminal code editor\n\n",
    "Usage:\n",
    "  vtcode [FILE[:LINE[:COLUMN]] | DIRECTORY]\n\n",
    "  vtcode --remote HOST [--remote-folder PATH] [--remote-install-dir PATH] [OPTIONS]\n\n",
    "  vtcode --remote-target NAME\n\n",
    "  vtcode --headless [DIRECTORY]\n\n",
    "  vtcode --install-theme SOURCE\n\n",
    "  vtcode --update | --rollback\n\n",
    "Arguments:\n",
    "  FILE                         Open a file, or create it when saved.\n\n",
    "  FILE:LINE[:COLUMN]           Open at a location (line/column start at 1).\n\n",
    "  DIRECTORY                    Open a project directory.\n",
    "                               With no path, reopen the folders that were\n",
    "                               open last time, or an empty editor window.\n",
    "                               Use '.' to open the current directory.\n\n",
    "Options:\n",
    "  -h, --help                   Show this help and exit without opening the UI.\n\n",
    "  -V, --version                Show the version and exit without opening the UI.\n\n",
    "  --remote HOST               Edit over SSH, using a local editor and buffers.\n",
    "                               HOST is [user@]hostname or an SSH config alias.\n",
    "                               Defaults: ssh -e none -tt HOST 'vtcode --headless'.\n\n",
    "  --remote-gui[=clipboard]    Show remote X11 windows locally. Add =clipboard\n",
    "                               to share text with applications on this host.\n\n",
    "  --end-remote-gui            End the display and its apps from a GUI terminal.\n\n",
    "  --remote-folder PATH        Open this folder on the remote host.\n",
    "                               Omit to use the remote working directory.\n\n",
    "  --remote-install-dir PATH   Remote directory containing the vtcode executable.\n",
    "                               Omit to find vtcode on the remote PATH.\n\n",
    "  --remote-launch-prefix CMD  Run this before the generated command, for example\n",
    "                               'submitcmd --queue dev'.\n\n",
    "  --remote-shell CMD          Run the launch inside a shell with its command\n",
    "                               flag, such as 'bash -ic' or 'bash -lc'.\n\n",
    "  --remote-command COMMAND    Supply the full remote command, including any\n",
    "                               folder. Use in place of the four options above.\n\n",
    "  --remote-target NAME        Connect to a target saved in the Remote sidebar.\n",
    "                               Uses .vtcode/remote-targets.json beside vtcode.\n\n",
    "  --ssh-command COMMAND       Replace the entire local SSH command prefix.\n",
    "                               Default: 'ssh -e none -tt' (-T for direct GUI\n",
    "                               sessions). HOST and the remote\n",
    "                               command are appended as separate arguments.\n",
    "                               Use shell-style quotes around paths with spaces;\n",
    "                               no local shell expansion is performed.\n\n",
    "  --headless [DIRECTORY]       Run the remote workspace service without a UI.\n",
    "                               Defaults to the current directory; used with\n",
    "                               a local VTCode --remote client, which then\n",
    "                               reopens its last folders on that connection.\n\n",
    "  --install-theme SOURCE       Install a color theme without opening the UI.\n",
    "                               SOURCE: vscodethemes.com theme link, local VSIX,\n",
    "                               ZIP, extension directory, or JSON/JSONC file.\n\n",
    "  --update                     Download, verify and install the latest release,\n",
    "                               without opening the UI. Windows that are already\n",
    "                               open keep their version until you restart them.\n\n",
    "  --rollback                   Restore the previous version before startup is confirmed.\n\n",
    "  --                           Treat remaining arguments as literal paths.\n",
    "                               Use it before a path starting with '-'.\n\n",
    "Examples:\n",
    "  vtcode .\n\n",
    "  vtcode remote\n\n",
    "  vtcode src/main.rs:42:5\n\n",
    "  vtcode -- -notes.txt\n\n",
    "  vtcode --remote user@host\n\n",
    "  vtcode --remote-target development\n\n",
    "  vtcode --remote user@host --remote-install-dir /opt/vtcode/bin --remote-folder '~/project'\n\n",
    "  vtcode --remote user@login-host --remote-shell 'bash -ic' --remote-launch-prefix 'submitcmd --queue dev'\n\n",
    "  vtcode --remote user@host --ssh-command 'ssh -e none -tt -vv -p 2222'\n",
);

pub(crate) fn write_help(output: &mut impl Write) -> std::io::Result<()> {
    output.write_all(HELP.as_bytes())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Help,
    Version,
    Editor(Option<OsString>),
    InstallTheme(String),
    /// `None`: no directory was given; serve the default (`.`).
    Headless(Option<PathBuf>),
    DetachedWindow(OsString),
    Update,
    Rollback,
    UpdateSelfTest,
    InstallOver {
        executable: PathBuf,
        manifest: PathBuf,
        archive: PathBuf,
    },
    Remote {
        program: OsString,
        args: Vec<OsString>,
        startup: RemoteStartup,
    },
    RemoteTarget(String),
    #[cfg(windows)]
    ConsoleHost(Vec<OsString>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Editor,
    InstallTheme,
    Headless,
    Remote,
    RemoteTarget,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum GuiMode {
    #[default]
    Off,
    Windows,
    Clipboard,
}

impl GuiMode {
    pub fn enabled(self) -> bool {
        self != Self::Off
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RemoteStartup {
    pub folder: String,
    pub install_dir: String,
    pub launch_prefix: String,
    pub shell: String,
    pub gui: GuiMode,
}

#[derive(Clone, Copy)]
pub(crate) enum StartupField {
    Folder,
    InstallDir,
    LaunchPrefix,
    Shell,
}

impl StartupField {
    fn flag(self) -> &'static str {
        match self {
            Self::Folder => "--remote-folder",
            Self::InstallDir => "--remote-install-dir",
            Self::LaunchPrefix => "--remote-launch-prefix",
            Self::Shell => "--remote-shell",
        }
    }
}

// Paths belong to the remote shell, regardless of the client's OS.
pub(crate) fn quote_remote_path(path: &str) -> String {
    if path == "~" {
        "\"$HOME\"".into()
    } else if let Some(relative) = path.strip_prefix("~/") {
        format!("\"$HOME\"/{}", shell_words::quote(relative))
    } else {
        shell_words::quote(path).into_owned()
    }
}

impl RemoteStartup {
    // The headless protocol carries application data, not shell keystrokes.
    // Direct GUI sessions need no remote terminal. Preserve it for job
    // launchers and interactive startup shells that may require one.
    pub(crate) fn ssh_tty_flag(&self) -> &'static str {
        if self.gui.enabled()
            && self.launch_prefix.trim().is_empty()
            && self.shell.trim().is_empty()
        {
            "-T"
        } else {
            "-tt"
        }
    }

    pub(crate) fn has_launch_settings(&self) -> bool {
        [
            &self.folder,
            &self.install_dir,
            &self.launch_prefix,
            &self.shell,
        ]
        .iter()
        .any(|s| !s.is_empty())
    }

    pub(crate) fn command(&self) -> Result<String, (StartupField, String)> {
        use StartupField::*;
        for (field, value) in [
            (Folder, &self.folder),
            (InstallDir, &self.install_dir),
            (LaunchPrefix, &self.launch_prefix),
            (Shell, &self.shell),
        ] {
            if value.chars().any(char::is_control) {
                return Err((
                    field,
                    "Use a single line without control characters.".into(),
                ));
            }
        }

        let mut command = format!("{} --headless", self.executable());
        if !self.folder.is_empty() {
            command.push_str(" -- ");
            command.push_str(&quote_remote_path(&self.folder));
        }
        if !self.launch_prefix.trim().is_empty() {
            command = format!("{} {command}", self.launch_prefix.trim());
        }
        self.in_shell(command).map_err(|error| (Shell, error))
    }

    /// The remote executable, quoted for a POSIX shell.
    pub(crate) fn executable(&self) -> String {
        if self.install_dir.trim().is_empty() {
            "vtcode".into()
        } else {
            let directory = self.install_dir.trim_end_matches('/');
            let path = format!("{directory}/vtcode");
            // A relative executable path must never be parsed as a shell option.
            if path.starts_with('-') {
                quote_remote_path(&format!("./{path}"))
            } else {
                quote_remote_path(&path)
            }
        }
    }

    /// Run `command` through the startup shell, if there is one.
    pub(crate) fn in_shell(&self, command: String) -> Result<String, String> {
        if self.shell.trim().is_empty() {
            return Ok(command);
        }
        let shell = command_words(&self.shell)?;
        Ok(format!(
            "{} {}",
            shell_words::join(shell),
            shell_words::quote(&command)
        ))
    }
}

fn command_words(command: &str) -> Result<Vec<String>, String> {
    let words = shell_words::split(command).map_err(|error| format!("Invalid quoting: {error}"))?;
    if !words
        .first()
        .is_some_and(|word| !word.is_empty() && !word.starts_with('-'))
    {
        return Err("Include an executable at the start of the command.".into());
    }
    Ok(words)
}

pub(crate) fn ssh_invocation(
    host: OsString,
    command: OsString,
    ssh: Option<&str>,
    startup: RemoteStartup,
) -> Result<Command, String> {
    let text = host
        .to_str()
        .ok_or("the remote host must be valid Unicode")?;
    if text.is_empty()
        || text.starts_with('-')
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("invalid HOST for --remote; use [user@]hostname or an SSH config alias".into());
    }
    let (program, mut args) = if let Some(ssh) = ssh {
        let mut words = command_words(ssh)
            .map_err(|error| format!("--ssh-command: {error}"))?
            .into_iter();
        (
            words.next().unwrap().into(),
            words.map(Into::into).collect(),
        )
    } else {
        (
            "ssh".into(),
            vec!["-e".into(), "none".into(), startup.ssh_tty_flag().into()],
        )
    };
    args.extend([host, command]);
    Ok(Command::Remote {
        program,
        args,
        startup,
    })
}

#[derive(Default)]
struct RemoteOptions {
    host: Option<OsString>,
    command: Option<OsString>,
    ssh: Option<OsString>,
    startup: RemoteStartup,
}
impl RemoteOptions {
    fn has_overrides(&self) -> bool {
        self.command.is_some() || self.ssh.is_some() || self.startup != RemoteStartup::default()
    }
    fn finish(self) -> Result<Command, String> {
        let host = self.host.ok_or("missing HOST for --remote")?;
        // Remote shell syntax belongs to the server's shell. Pass it as one
        // argument, preserving a full override byte for byte.
        let command = match self.command {
            Some(_) if self.startup.has_launch_settings() => return Err(
                "--remote-command cannot be combined with --remote-folder, --remote-install-dir, --remote-launch-prefix or --remote-shell".into(),
            ),
            Some(command) => command,
            None => self.startup.command()
                .map_err(|(field, error)| format!("{}: {error}", field.flag()))?
                .into(),
        };
        let ssh = self
            .ssh
            .as_ref()
            .map(|value| value.to_str().ok_or("--ssh-command must be valid Unicode"))
            .transpose()?;
        ssh_invocation(host, command, ssh, self.startup)
    }
}

#[cfg(windows)]
pub(crate) fn console_host_separator(args: &[OsString]) -> Option<usize> {
    let separator = match args.get(2)?.to_str()? {
        "--" => 2,
        "--stdin" | "--stdin-pipe" if !args.get(3)?.is_empty() => 4,
        _ => return None,
    };
    (!args[0].is_empty()
        && !args[1].is_empty()
        && args.get(separator)? == "--"
        && !args.get(separator + 1)?.is_empty())
    .then_some(separator)
}

fn is_option(arg: &std::ffi::OsStr) -> bool {
    arg != "-" && arg.as_encoded_bytes().starts_with(b"-")
}

fn operand(value: &mut Option<OsString>, arg: OsString) -> Result<(), String> {
    if arg.is_empty() {
        return Err("a file, directory, or theme source cannot be empty".into());
    }
    if value.is_some() {
        return Err(format!(
            "unexpected argument {arg:?}; expected only one path or theme source"
        ));
    }
    *value = Some(arg);
    Ok(())
}

fn option_value(
    flag: &str,
    inline: Option<&str>,
    args: &mut std::iter::Peekable<impl Iterator<Item = OsString>>,
) -> Result<OsString, String> {
    let value: OsString = match inline {
        Some(value) => value.into(),
        None if args.peek().is_some_and(|arg| !is_option(arg)) => args.next().unwrap(),
        None => return Err(format!("missing value for {flag}")),
    };
    if value.is_empty()
        || value.to_str().is_some_and(|value| value.trim().is_empty())
        || value.as_encoded_bytes().contains(&0)
    {
        return Err(format!(
            "{flag} requires a nonempty value without NUL characters"
        ));
    }
    Ok(value)
}

pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|arg| arg == "--detached-window") {
        args.next();
        let endpoint = option_value("--detached-window", None, &mut args)?;
        if args.next().is_some() {
            return Err("unexpected arguments after the detached window endpoint".into());
        }
        return Ok(Command::DetachedWindow(endpoint));
    }
    if args.peek().is_some_and(|arg| arg == INSTALL_OVER) {
        args.next();
        let paths: Vec<PathBuf> = args.map(PathBuf::from).collect();
        let [executable, manifest, archive] = <[PathBuf; 3]>::try_from(paths)
            .map_err(|_| format!("{INSTALL_OVER} takes EXECUTABLE MANIFEST ARCHIVE"))?;
        return Ok(Command::InstallOver {
            executable,
            manifest,
            archive,
        });
    }
    let update = match args.peek().and_then(|arg| arg.to_str()) {
        Some("--update") => Some(Command::Update),
        Some("--rollback") => Some(Command::Rollback),
        Some(UPDATE_SELF_TEST) => Some(Command::UpdateSelfTest),
        _ => None,
    };
    if let Some(command) = update {
        let flag = args.next().unwrap_or_default();
        return match args.next() {
            None => Ok(command),
            Some(arg) if arg == "--help" || arg == "-h" => Ok(Command::Help),
            Some(_) => Err(format!(
                "{} does not take any other arguments",
                flag.to_string_lossy()
            )),
        };
    }
    let mut mode = Mode::Editor;
    let mut remote = RemoteOptions::default();
    let mut value = None;
    let mut help = false;
    let mut version = false;
    while let Some(arg) = args.next() {
        let (flag, inline) = arg.to_str().map_or(("", None), |text| {
            text.split_once('=')
                .map_or((text, None), |(flag, value)| (flag, Some(value)))
        });
        match flag {
            "--" if inline.is_none() => {
                for arg in args {
                    operand(&mut value, arg)?;
                }
                break;
            }
            "-h" | "--help" if inline.is_none() => help = true,
            "-V" | "--version" if inline.is_none() => version = true,
            "--remote-gui" => {
                if !matches!(mode, Mode::Editor | Mode::Remote) || value.is_some() {
                    return Err("--remote-gui requires --remote HOST".into());
                }
                if remote.startup.gui.enabled() {
                    return Err("--remote-gui may only be specified once".into());
                }
                remote.startup.gui = match inline {
                    None => GuiMode::Windows,
                    Some("clipboard") => GuiMode::Clipboard,
                    _ => return Err("Use --remote-gui or --remote-gui=clipboard".into()),
                };
            }
            "--remote-command"
            | "--ssh-command"
            | "--remote-folder"
            | "--remote-install-dir"
            | "--remote-launch-prefix"
            | "--remote-shell" => {
                if !matches!(mode, Mode::Editor | Mode::Remote) || value.is_some() {
                    return Err(format!(
                        "argument {flag} requires --remote HOST and cannot be combined with another command or path"
                    ));
                }
                match flag {
                    "--remote-command" | "--ssh-command" => {
                        let slot = if flag == "--remote-command" {
                            &mut remote.command
                        } else {
                            &mut remote.ssh
                        };
                        if slot.is_some() {
                            return Err(format!("argument {flag} may only be specified once"));
                        }
                        *slot = Some(option_value(flag, inline, &mut args)?);
                    }
                    _ => {
                        let slot = match flag {
                            "--remote-folder" => &mut remote.startup.folder,
                            "--remote-install-dir" => &mut remote.startup.install_dir,
                            "--remote-launch-prefix" => &mut remote.startup.launch_prefix,
                            "--remote-shell" => &mut remote.startup.shell,
                            _ => unreachable!(),
                        };
                        if !slot.is_empty() {
                            return Err(format!("argument {flag} may only be specified once"));
                        }
                        *slot = option_value(flag, inline, &mut args)?
                            .into_string()
                            .map_err(|_| format!("{flag} must be valid Unicode"))?;
                    }
                }
            }
            "--remote" | "--remote-target" => {
                if mode != Mode::Editor || value.is_some() {
                    return Err(format!(
                        "argument {flag} cannot be combined with another command or path"
                    ));
                }
                if flag == "--remote-target" && remote.has_overrides() {
                    return Err("--remote-target cannot be combined with SSH or remote launch options. Edit the saved target to change its settings.".into());
                }
                mode = if flag == "--remote" {
                    Mode::Remote
                } else {
                    Mode::RemoteTarget
                };
                // Missing hosts are deferred until after --help/--version.
                if inline.is_some() || args.peek().is_some_and(|arg| !is_option(arg)) {
                    remote.host = Some(option_value(flag, inline, &mut args)?);
                }
            }
            "--headless" | "--install-theme" if inline.is_none() => {
                if mode != Mode::Editor || value.is_some() || remote.has_overrides() {
                    return Err(format!(
                        "argument {arg:?} cannot be combined with another command or path"
                    ));
                }
                mode = if flag == "--headless" {
                    Mode::Headless
                } else {
                    Mode::InstallTheme
                };
            }
            #[cfg(windows)]
            "--headless-console-host"
                if inline.is_none()
                    && mode == Mode::Editor
                    && value.is_none()
                    && !remote.has_overrides() =>
            {
                let args: Vec<_> = args.collect();
                if console_host_separator(&args).is_none() {
                    return Err("invalid internal console host arguments".into());
                }
                return Ok(if help {
                    Command::Help
                } else if version {
                    Command::Version
                } else {
                    Command::ConsoleHost(args)
                });
            }
            _ if is_option(&arg) => return Err(format!("unknown option {arg:?}")),
            _ => operand(&mut value, arg)?,
        }
    }
    if help {
        return Ok(Command::Help);
    }
    if version {
        return Ok(Command::Version);
    }
    if mode != Mode::Remote && remote.has_overrides() {
        return Err("SSH and remote launch options require --remote HOST".into());
    }
    match mode {
        Mode::Editor => Ok(Command::Editor(value)),
        Mode::RemoteTarget => {
            if value.is_some() {
                return Err("--remote-target cannot be combined with a path".into());
            }
            let name = remote
                .host
                .ok_or("missing NAME for --remote-target")?
                .into_string()
                .map_err(|_| "the remote target name must be valid Unicode")?;
            if name.trim().is_empty() || name.chars().any(char::is_control) {
                return Err("invalid NAME for --remote-target".into());
            }
            Ok(Command::RemoteTarget(name))
        }
        Mode::Remote => {
            if let Some(value) = value {
                return Err(format!(
                    "unexpected path {value:?} with --remote. Use --remote-folder to specify the remote folder."
                ));
            }
            remote.finish()
        }
        Mode::Headless => Ok(Command::Headless(value.map(PathBuf::from))),
        Mode::InstallTheme => {
            let source = value.ok_or("missing SOURCE for --install-theme")?;
            let source = source
                .into_string()
                .map_err(|_| "the theme source must be valid Unicode")?;
            Ok(Command::InstallTheme(source))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parsed(args: &[&str]) -> Command {
        parse(args.iter().map(OsString::from)).unwrap()
    }
    fn remote(program: &str, args: &[&str]) -> Command {
        Command::Remote {
            program: program.into(),
            args: args.iter().map(Into::into).collect(),
            startup: RemoteStartup::default(),
        }
    }

    #[test]
    fn ordinary_launches_keep_paths_locations_and_former_command_names() {
        assert_eq!(parsed(&[]), Command::Editor(None));
        for path in [
            ".",
            "remote",
            "bridge",
            "new file.rs",
            "src/main.rs:42:5",
            "C:\\project\\file.rs:8",
            "café/🦀.rs",
            "-",
            "name=value",
        ] {
            assert_eq!(parsed(&[path]), Command::Editor(Some(path.into())));
        }
    }

    #[test]
    fn update_commands_stand_alone() {
        assert_eq!(parsed(&["--update"]), Command::Update);
        assert_eq!(parsed(&["--rollback"]), Command::Rollback);
        assert_eq!(parsed(&["--update-self-test"]), Command::UpdateSelfTest);
        assert_eq!(parsed(&["--update", "--help"]), Command::Help);
        assert!(parse(["--update", "file"].map(OsString::from)).is_err());
        assert_eq!(
            parsed(&["--", "--update"]),
            Command::Editor(Some("--update".into()))
        );
    }

    #[test]
    fn saved_remote_target_arguments_are_validated_without_loading_configuration() {
        assert_eq!(
            parsed(&["--remote-target", "Development"]),
            Command::RemoteTarget("Development".into())
        );
        assert_eq!(
            parsed(&["--remote-target=My server"]),
            Command::RemoteTarget("My server".into())
        );
        assert_eq!(parsed(&["--remote-target", "--help"]), Command::Help);
        assert_eq!(
            parsed(&["--remote-target", "Missing", "--version"]),
            Command::Version
        );
        for args in [
            vec!["--remote-target"],
            vec!["--remote-target", "one", "--remote", "host"],
            vec!["--remote", "host", "--remote-target", "one"],
            vec!["--remote-target", "one", "path"],
            vec!["--remote-target", "one", "--remote-command", "custom"],
            vec!["--ssh-command", "ssh", "--remote-target", "one"],
            vec!["--remote-target=  "],
            vec!["--remote-target", "line\nbreak"],
            vec!["--headless", "--remote-target", "one"],
        ] {
            assert!(parse(args.iter().map(OsString::from)).is_err(), "{args:?}");
        }
    }
    #[test]
    fn help_and_version_do_not_launch_remote_commands() {
        for args in [
            vec!["--help"],
            vec!["-h"],
            vec!["file.rs", "--help"],
            vec!["--headless", "--help"],
            vec!["--install-theme", "-h"],
            vec!["--remote", "--help"],
            vec!["--remote", "user@host", "--help"],
            vec![
                "--remote",
                "user@host",
                "--ssh-command",
                "do-not-launch",
                "--help",
            ],
        ] {
            assert_eq!(parsed(&args), Command::Help);
        }
        for args in [
            vec!["--version"],
            vec!["-V"],
            vec!["file.rs", "-V"],
            vec!["--remote", "--version"],
        ] {
            assert_eq!(parsed(&args), Command::Version);
        }
    }
    #[test]
    fn separator_preserves_option_and_command_named_paths() {
        for path in [
            "--help",
            "--headless",
            "--remote",
            "-notes.txt",
            "remote",
            "bridge",
        ] {
            assert_eq!(parsed(&["--", path]), Command::Editor(Some(path.into())));
        }
        assert_eq!(
            parsed(&["--headless", "--", "-project"]),
            Command::Headless(Some("-project".into()))
        );
        assert_eq!(
            parsed(&["--install-theme", "--", "-theme.json"]),
            Command::InstallTheme("-theme.json".into())
        );
    }
    #[test]
    fn non_ui_commands_keep_their_operands() {
        assert_eq!(parsed(&["--headless"]), Command::Headless(None));
        assert_eq!(
            parsed(&["--headless", "project folder"]),
            Command::Headless(Some("project folder".into()))
        );
        assert_eq!(
            parsed(&[
                "--install-theme",
                "https://vscodethemes.com/e/owner.theme/dark"
            ]),
            Command::InstallTheme("https://vscodethemes.com/e/owner.theme/dark".into())
        );
    }
    #[test]
    fn remote_defaults_append_host_and_one_opaque_launch_command() {
        for host in [
            "henri@192.168.50.144",
            "work-cluster",
            "user@[::1]",
            "host.example",
        ] {
            assert_eq!(
                parsed(&["--remote", host]),
                remote("ssh", &["-e", "none", "-tt", host, "vtcode --headless"])
            );
        }
        assert_eq!(
            parsed(&["--remote=work-cluster"]),
            parsed(&["--remote", "work-cluster"])
        );
        let command =
            "bash -ic 'aapsubmit --queue short /opt/VTCode/vtcode --headless \"/my project/λ🦀\"'";
        assert_eq!(
            parsed(&["--remote", "user@login", "--remote-command", command]),
            remote("ssh", &["-e", "none", "-tt", "user@login", command])
        );
        assert_eq!(
            parsed(&["--remote-command", command, "--remote=user@login"]),
            parsed(&[
                "--remote=user@login",
                &format!("--remote-command={command}")
            ])
        );
    }

    #[test]
    fn remote_paths_and_scheduler_are_passed_inside_the_startup_shell() {
        let Command::Remote {
            program,
            args,
            startup,
        } = parsed(&[
            "--remote-install-dir=~/VT Code's $bin/",
            "--remote",
            "cluster",
            "--remote-folder",
            "/work/project's $data",
            "--remote-shell",
            "bash -ic",
            "--remote-launch-prefix",
            "submitcmd --queue 'team dev'",
        ])
        else {
            panic!("Expected an SSH command");
        };
        assert_eq!(program, "ssh");
        assert_eq!(&args[..4], &["-e", "none", "-tt", "cluster"]);
        assert_eq!(args.len(), 5);
        let shell = shell_words::split(args[4].to_str().unwrap()).unwrap();
        assert_eq!(&shell[..2], &["bash", "-ic"]);
        assert_eq!(shell.len(), 3);
        assert!(shell[2].starts_with("submitcmd --queue 'team dev' \"$HOME\"/"));
        assert_eq!(
            shell_words::split(&shell[2]).unwrap(),
            [
                "submitcmd",
                "--queue",
                "team dev",
                "$HOME/VT Code's $bin/vtcode",
                "--headless",
                "--",
                "/work/project's $data"
            ]
        );
        assert_eq!(startup.install_dir, "~/VT Code's $bin/");
    }

    #[test]
    fn remote_install_directory_and_folder_work_independently() {
        for (option, value, expected) in [
            (
                "--remote-install-dir",
                "/opt/vtcode/bin/",
                "/opt/vtcode/bin/vtcode --headless",
            ),
            ("--remote-install-dir", "/", "/vtcode --headless"),
            (
                "--remote-folder",
                "~/project",
                "vtcode --headless -- \"$HOME\"/project",
            ),
            (
                "--remote-launch-prefix",
                "submitcmd --",
                "submitcmd -- vtcode --headless",
            ),
            ("--remote-shell", "bash -lc", "bash -lc 'vtcode --headless'"),
        ] {
            let Command::Remote { args, .. } = parsed(&["--remote", "host", option, value]) else {
                panic!("Expected an SSH command");
            };
            assert_eq!(args.last().unwrap(), expected);
        }
    }

    #[test]
    fn ssh_override_replaces_all_defaults_and_never_runs_a_local_shell() {
        let ssh = r#"'C:\Program Files\OpenSSH\ssh.exe' -e none -tt -vv -p 2222 -i 'C:\Keys\my key' -o 'ProxyCommand=ssh -W %h:%p jump'"#;
        let command = "submitcmd --cores 1 vtcode --headless '/my project'";
        assert_eq!(
            parsed(&[
                "--ssh-command",
                ssh,
                "--remote-command",
                command,
                "--remote",
                "user@host"
            ]),
            remote(
                r"C:\Program Files\OpenSSH\ssh.exe",
                &[
                    "-e",
                    "none",
                    "-tt",
                    "-vv",
                    "-p",
                    "2222",
                    "-i",
                    r"C:\Keys\my key",
                    "-o",
                    "ProxyCommand=ssh -W %h:%p jump",
                    "user@host",
                    command
                ]
            )
        );
        assert_eq!(
            parsed(&["--remote=alias", "--ssh-command=wrapper --custom"]),
            remote("wrapper", &["--custom", "alias", "vtcode --headless"])
        );
        assert_eq!(
            parsed(&["--remote", "alias", "--ssh-command", "ssh -v"]),
            remote("ssh", &["-v", "alias", "vtcode --headless"])
        );
        assert_eq!(
            parsed(&[
                "--remote",
                "alias",
                "--ssh-command",
                "ssh '$HOME' ';' '$(touch x)'",
                "--remote-command",
                "printf '%s' \"$HOME\"; exec vtcode --headless"
            ]),
            remote(
                "ssh",
                &[
                    "$HOME",
                    ";",
                    "$(touch x)",
                    "alias",
                    "printf '%s' \"$HOME\"; exec vtcode --headless"
                ]
            )
        );
    }
    #[test]
    fn invalid_flags_missing_values_and_extras_are_rejected() {
        for args in [
            vec!["--unknown"],
            vec!["-x"],
            vec!["file.rs", "--unknown"],
            vec!["--help", "--unknown"],
            vec!["--headless", "--unknown"],
            vec!["--install-theme"],
            vec!["--install-theme", "--unknown"],
            vec!["file.rs", "extra.rs"],
            vec!["--headless", ".", "extra"],
            vec!["--install-theme", "theme.json", "extra"],
            vec!["--headless", "--install-theme", "theme.json"],
            vec!["file.rs", "--headless"],
            vec![""],
            vec!["--headless", ""],
            vec!["--install-theme", ""],
            vec!["--remote"],
            vec!["--remote", "--"],
            vec!["--remote="],
            vec!["--remote", ""],
            vec!["--remote", "-bad-host"],
            vec!["--remote=-bad-host"],
            vec!["--remote", "user@bad host"],
            vec!["--remote", "bad\nhost"],
            vec!["--remote", "host", "local-path"],
            vec!["--remote", "host", "--", "path"],
            vec!["local-path", "--remote", "host"],
            vec!["--remote", "host", "--remote", "other"],
            vec!["--headless", "--remote", "host"],
            vec!["--remote", "host", "--headless"],
            vec!["--remote-command", "vtcode --headless"],
            vec!["--remote-install-dir", "/opt/vtcode/bin"],
            vec!["--remote-target", "dev", "--remote-folder", "/var/dev"],
            vec!["--remote", "host", "--remote-shell", "bash 'broken"],
            vec!["--remote", "host", "--remote-shell=--norc"],
            vec!["--remote", "host", "--remote-install-dir", "line\nbreak"],
            vec![
                "--remote",
                "host",
                "--remote-folder",
                "one",
                "--remote-folder=two",
            ],
            vec![
                "--remote",
                "host",
                "--remote-command",
                "custom",
                "--remote-install-dir=/opt/vtcode/bin",
            ],
            vec!["--ssh-command", "ssh"],
            vec!["--remote", "host", "--remote-command"],
            vec!["--remote", "host", "--remote-command", ""],
            vec!["--remote", "host", "--remote-command", "   "],
            vec!["--remote", "host", "--remote-command", "bad\0command"],
            vec!["--remote", "host", "--ssh-command"],
            vec!["--remote", "host", "--ssh-command", ""],
            vec!["--remote", "host", "--ssh-command", "   "],
            vec!["--remote", "host", "--ssh-command", "'' -tt"],
            vec!["--remote", "host", "--ssh-command=-vv"],
            vec!["--remote", "host", "--ssh-command", "ssh 'broken"],
            vec![
                "--remote",
                "host",
                "--ssh-command",
                "ssh",
                "--ssh-command",
                "other",
            ],
            vec![
                "--remote",
                "host",
                "--remote-command",
                "one",
                "--remote-command",
                "two",
            ],
            vec!["--remote-command", "cmd", "--headless"],
            vec!["--install-theme", "x", "--ssh-command", "ssh"],
            vec!["remote", "ssh"],
        ] {
            assert!(parse(args.iter().map(OsString::from)).is_err(), "{args:?}");
        }
    }
    #[cfg(unix)]
    #[test]
    fn native_paths_and_remote_command_arguments_do_not_require_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let path = OsString::from_vec(b"name-\xff.rs".to_vec());
        assert_eq!(
            parse([path.clone()]).unwrap(),
            Command::Editor(Some(path.clone()))
        );
        assert_eq!(
            parse(["--headless".into(), path.clone()]).unwrap(),
            Command::Headless(Some(path.clone().into()))
        );
        assert_eq!(
            parse([
                "--remote".into(),
                "host".into(),
                "--remote-command".into(),
                path.clone()
            ])
            .unwrap(),
            Command::Remote {
                program: "ssh".into(),
                args: vec![
                    "-e".into(),
                    "none".into(),
                    "-tt".into(),
                    "host".into(),
                    path
                ],
                startup: RemoteStartup::default(),
            }
        );
        assert!(
            parse([OsString::from_vec(b"--bad-\xff".to_vec())])
                .unwrap_err()
                .contains("unknown option")
        );
    }
    #[cfg(windows)]
    #[test]
    fn console_host_validates_its_header_and_forwards_child_flags() {
        for input in [
            &[][..],
            &["--stdin", "payload path"],
            &["--stdin-pipe", "protocol"],
        ] {
            let args = [
                &["input-pipe", "output-pipe"][..],
                input,
                &["--", "ssh", "--help"],
            ]
            .concat()
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>();
            assert_eq!(
                parse(std::iter::once("--headless-console-host".into()).chain(args.clone()))
                    .unwrap(),
                Command::ConsoleHost(args)
            );
        }
        for args in [
            vec!["--headless-console-host"],
            vec!["--headless-console-host", "a", "b", "ssh"],
            vec!["--headless-console-host", "a", "b", "--", ""],
            vec![
                "--headless-console-host",
                "a",
                "b",
                "--stdin",
                "",
                "--",
                "ssh",
            ],
            vec![
                "--headless-console-host",
                "a",
                "b",
                "--stdin-pipe",
                "p",
                "--",
            ],
            vec![
                "--headless-console-host",
                "a",
                "b",
                "--stdin-pipe",
                "p",
                "ssh",
            ],
        ] {
            assert!(parse(args.iter().map(OsString::from)).is_err());
        }
    }
}
