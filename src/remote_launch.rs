//! SSH authentication and launch output followed by a local App. Only this
//! connection phase forwards keys. Once attached, the SSH stream carries operations,
//! never editor input or remotely rendered screen updates.
use super::*;
use crate::{app_event_loop::TerminalEventPump, background::UiWake};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use std::{
    ffi::OsString,
    io::{BufReader, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
#[cfg(windows)]
#[path = "remote_console.rs"]
mod console;
#[cfg(windows)]
pub(crate) use console::run_host;

trait LoginWriter: Write + Send {
    /// Once the service is ready, protocol records may use a different
    /// stream from the console that handles interactive SSH prompts.
    fn protocol(&mut self) -> &mut dyn Write;

    fn key(
        &mut self,
        key: crossterm::event::KeyEvent,
        app_cursor: bool,
        win32: bool,
    ) -> io::Result<()> {
        let mut result = Ok(());
        crate::input_terminal::write_key(key, app_cursor, win32, |bytes| {
            if result.is_ok() {
                result = self.write_all(bytes);
            }
        });
        result
    }
}
#[cfg(not(windows))]
struct ByteWriter(Box<dyn Write + Send>);
#[cfg(not(windows))]
impl Write for ByteWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
#[cfg(not(windows))]
impl LoginWriter for ByteWriter {
    fn protocol(&mut self) -> &mut dyn Write {
        self
    }
}
struct Transport {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn LoginWriter>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    #[cfg(windows)]
    console_output: Option<Box<dyn Read + Send>>,
}
enum Input {
    Text(Vec<u8>),
    Key(crossterm::event::KeyEvent, bool, bool),
}

#[derive(Clone)]
pub(crate) struct Launch {
    program: OsString,
    args: Vec<OsString>,
    startup: crate::cli::RemoteStartup,
    host: Option<OsString>,
    /// Windows only: SSH reads this file instead of console input.
    #[cfg_attr(not(windows), allow(dead_code))]
    stdin: Option<PathBuf>,
}
// Matching a running transport still compares the actual commands.
impl PartialEq for Launch {
    fn eq(&self, other: &Self) -> bool {
        self.program == other.program
            && self.args == other.args
            && self.startup.gui == other.startup.gui
    }
}
impl Eq for Launch {}
/// Retain the exact opaque SSH/job command and its original working directory.
/// Reconnection must not invent a scheduler command or depend on a node address.
pub(crate) struct Recipe {
    launch: Launch,
    cwd: PathBuf,
    pub(crate) diagnostics: super::diagnostics::Log,
}
impl Recipe {
    pub(crate) fn gui_mode(&self) -> crate::gui::Mode {
        self.launch.startup.gui
    }

    pub(crate) fn matches(&self, launch: &Launch) -> bool {
        self.launch == *launch
    }
    pub(crate) fn launch(&self) -> &Launch {
        &self.launch
    }
    pub(crate) fn target(&self) -> Option<crate::remote_targets::Target> {
        let split = self.launch.args.len().checked_sub(2)?;
        let host = self.launch.args[split].to_str()?.to_string();
        let remote = self.launch.args[split + 1].to_str()?;
        let prefix: Vec<_> = std::iter::once(self.launch.program.to_str()?)
            .chain(
                self.launch.args[..split]
                    .iter()
                    .map(|arg| arg.to_str())
                    .collect::<Option<Vec<_>>>()?,
            )
            .collect();
        let ssh_command = if prefix == ["ssh", "-e", "none", self.launch.startup.ssh_tty_flag()] {
            String::new()
        } else {
            shell_words::join(prefix)
        };
        let startup = &self.launch.startup;
        Some(crate::remote_targets::Target {
            name: host.clone(),
            host,
            folder: startup.folder.clone(),
            install_dir: startup.install_dir.clone(),
            launch_prefix: startup.launch_prefix.clone(),
            shell: startup.shell.clone(),
            gui: startup.gui,
            remote_command: if startup.has_launch_settings() || remote == "vtcode --headless" {
                String::new()
            } else {
                remote.into()
            },
            ssh_command,
        })
    }
    pub(crate) fn start(&self, size: ratatui::layout::Size, wake: UiWake) -> io::Result<Setup> {
        self.launch
            .clone()
            .start_with_log(size, wake, &self.cwd, self.diagnostics.clone())
    }
}
impl Launch {
    // An explicitly supplied SSH command takes precedence over the default
    // for the launch. The final two arguments are the host and remote command.
    fn requests_pty(&self) -> bool {
        self.args[..self.args.len().saturating_sub(2)]
            .iter()
            .rev()
            .find_map(|arg| match arg.to_str()? {
                "-t" | "-tt" | "-ttt" => Some(true),
                "-T" => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }

    #[cfg(test)]
    pub(crate) fn new(program: OsString, args: Vec<OsString>) -> Self {
        Self {
            program,
            args,
            startup: Default::default(),
            host: None,
            stdin: None,
        }
    }
    pub(crate) fn with_startup(
        program: OsString,
        args: Vec<OsString>,
        startup: crate::cli::RemoteStartup,
    ) -> Self {
        // CLI and saved targets both append HOST and the remote command to argv.
        let host = args[args.len() - 2].clone();
        Self {
            program,
            args,
            startup,
            host: Some(host),
            stdin: None,
        }
    }
    fn legacy_identity(&self) -> Vec<u8> {
        let mut identity = Vec::new();
        for arg in std::iter::once(&self.program).chain(&self.args) {
            let bytes = arg.as_encoded_bytes();
            identity.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            identity.extend_from_slice(bytes);
        }
        identity
    }

    pub(crate) fn ssh_identity(&self) -> Option<workspace::SshIdentity> {
        self.host
            .as_ref()
            .map(|host| workspace::SshIdentity::new(host, self.legacy_identity()))
    }

    fn workspace(&self, client: client::Client) -> workspace::Workspace {
        match self.ssh_identity() {
            Some(identity) => workspace::Workspace::with_ssh_identity(client, identity),
            None => workspace::Workspace::with_connection_identity(client, &self.legacy_identity()),
        }
    }
    #[cfg(test)]
    pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> io::Result<Option<Self>> {
        match crate::cli::parse(args)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
        {
            crate::cli::Command::Remote {
                program,
                args,
                startup,
            } => Ok(Some(Self::with_startup(program, args, startup))),
            _ => Ok(None),
        }
    }
    pub(crate) fn start(self, size: ratatui::layout::Size, wake: UiWake) -> io::Result<Setup> {
        self.start_in(size, wake, &std::env::current_dir()?)
    }
    pub(crate) fn start_in(
        self,
        size: ratatui::layout::Size,
        wake: UiWake,
        cwd: &Path,
    ) -> io::Result<Setup> {
        self.start_with_log(size, wake, cwd, Default::default())
    }
    fn start_with_log(
        self,
        size: ratatui::layout::Size,
        wake: UiWake,
        cwd: &Path,
        log: super::diagnostics::Log,
    ) -> io::Result<Setup> {
        let trace = log.begin(&self.program);
        let result = self.start_attempt(size, wake, cwd, trace.clone());
        if let Err(error) = &result {
            trace.event("Launch failed", &error.to_string());
        }
        result
    }
    fn start_attempt(
        self,
        size: ratatui::layout::Size,
        wake: UiWake,
        cwd: &Path,
        trace: super::diagnostics::Attempt,
    ) -> io::Result<Setup> {
        self.start_session(size, wake, cwd, trace, |io, recipe| {
            let trace = io.trace.clone();
            let result = discover(io).and_then(|client| {
                let launch = &recipe.launch;
                if launch.startup.gui.enabled() {
                    use sha2::{Digest, Sha256};
                    let mut hash = Sha256::new();
                    hash.update(launch.legacy_identity());
                    hash.update(client.hello().root_uri.as_bytes());
                    let key = format!("{:x}", hash.finalize());
                    crate::gui::attach(
                        &client,
                        &key[..32],
                        launch.startup.gui,
                        launch.requests_pty(),
                    )
                    .map_err(|e| io::Error::other(format!("Remote GUI: {e}")))?;
                }
                Ok(launch.workspace(client))
            });
            if let Err(error) = &result {
                trace.event("Setup failed", &error.to_string());
            }
            result
        })
    }

    /// The same SSH command with another remote command: the last argument.
    pub(crate) fn with_remote_command(&self, command: String) -> Self {
        let mut launch = self.clone();
        if let Some(last) = launch.args.last_mut() {
            *last = command.into();
        }
        launch
    }

    /// SSH sends `path` as the remote command's input, without a remote
    /// terminal, which would change the bytes. Console input is slow on
    /// Windows, so bulk data goes this way there.
    #[cfg(windows)]
    pub(crate) fn with_stdin_file(&self, path: PathBuf) -> Self {
        let mut launch = self.clone();
        let split = launch.args.len().saturating_sub(2);
        let mut options: Vec<OsString> = launch.args[..split]
            .iter()
            .filter(|arg| !matches!(arg.to_str(), Some("-t" | "-tt" | "-ttt")))
            .cloned()
            .collect();
        options.push("-T".into());
        options.extend(launch.args[split..].iter().cloned());
        launch.args = options;
        launch.stdin = Some(path);
        launch
    }

    pub(crate) fn startup(&self) -> &crate::cli::RemoteStartup {
        &self.startup
    }

    /// The SSH host, as given on the command line or in a saved target.
    pub(crate) fn host(&self) -> Option<String> {
        let index = self.args.len().checked_sub(2)?;
        Some(self.args[index].to_string_lossy().into_owned())
    }

    /// Run a remote shell command in the sign-in terminal. `work` reads its
    /// output and may write to its input once the user has signed in.
    pub(crate) fn start_script(
        self,
        size: ratatui::layout::Size,
        wake: UiWake,
        work: impl FnOnce(&mut ScriptIo) -> Result<String, String> + Send + 'static,
    ) -> io::Result<Script> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
        let trace = super::diagnostics::Log::default().begin(&self.program);
        self.start_session(size, wake, &cwd, trace, move |mut io, _| work(&mut io))
    }

    fn start_session<T: Send + 'static>(
        self,
        size: ratatui::layout::Size,
        wake: UiWake,
        cwd: &Path,
        trace: super::diagnostics::Attempt,
        work: impl FnOnce(ScriptIo, &Recipe) -> T + Send + 'static,
    ) -> io::Result<Session<T>> {
        trace.event("Local directory", &cwd.to_string_lossy());
        let recipe = Arc::new(Recipe {
            launch: self.clone(),
            cwd: cwd.to_owned(),
            diagnostics: trace.log.clone(),
        });
        #[cfg(windows)]
        let transport = console::spawn(
            &self.program,
            &self.args,
            size,
            cwd,
            self.stdin.as_deref(),
            self.startup.gui.enabled() && !self.requests_pty(),
        )?;
        #[cfg(not(windows))]
        let transport = {
            let pair = portable_pty::native_pty_system()
                .openpty(portable_pty::PtySize {
                    rows: size.height.saturating_sub(2).max(2),
                    cols: size.width.max(2),
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(io::Error::other)?;
            let mut command = portable_pty::CommandBuilder::new(self.program);
            command.cwd(cwd);
            for arg in self.args {
                command.arg(arg);
            }
            command.env("TERM", "xterm-256color");
            command.env("TERM_PROGRAM", "vtcode");
            let child = pair
                .slave
                .spawn_command(command)
                .map_err(io::Error::other)?;
            drop(pair.slave);
            let reader = pair.master.try_clone_reader().map_err(io::Error::other)?;
            let writer = Box::new(ByteWriter(
                pair.master.take_writer().map_err(io::Error::other)?,
            ));
            Transport {
                child,
                master: pair.master,
                reader,
                writer,
            }
        };
        let Transport {
            mut child,
            master,
            reader,
            writer,
            #[cfg(windows)]
            job,
            #[cfg(windows)]
            console_output,
        } = transport;
        #[cfg(windows)]
        let waiting_job = job.as_ref().map(|job| job.try_clone()).transpose()?;
        let killer = child.clone_killer();
        let writer = SharedWriter(Arc::new(Mutex::new(writer)));
        let attached = Arc::new(AtomicBool::new(false));
        let termination = Arc::new(AtomicBool::new(false));
        let owned = Arc::new(Process {
            killer: Mutex::new(killer),
            master: Mutex::new(master),
            trace: trace.clone(),
            termination: termination.clone(),
            #[cfg(windows)]
            job,
        });
        let (output, incoming) = mpsc::sync_channel(32);
        #[cfg(windows)]
        if let Some(mut console) = console_output {
            let side_output = output.clone();
            let side_attached = attached.clone();
            let side_wake = wake.clone();
            let side_trace = trace.clone();
            std::thread::Builder::new()
                .name("remote-console-prompts".into())
                .spawn(move || {
                    let mut bytes = [0; 4096];
                    while let Ok(count) = console.read(&mut bytes) {
                        if count == 0 {
                            break;
                        }
                        side_trace.output("Console", &bytes[..count]);
                        // Authentication may write directly to CONOUT$ instead of
                        // stderr. Display that during login; protocol bytes always
                        // use the separate, lossless data pipe.
                        if !side_attached.load(Ordering::Acquire) {
                            if side_output.send(bytes[..count].to_vec()).is_err() {
                                break;
                            }
                            side_wake.notify();
                        }
                    }
                })?;
        }
        let (ready, endpoint) = mpsc::sync_channel(1);
        let (keys, outgoing) = mpsc::sync_channel::<Input>(32);
        let input_phase = attached.clone();
        let input_writer = writer.clone();
        let input_wake = wake.clone();
        std::thread::Builder::new()
            .name("remote-login-input".into())
            .spawn(move || {
                for input in outgoing {
                    let mut login = input_writer.0.lock().unwrap();
                    if input_phase.load(Ordering::Acquire) {
                        break;
                    }
                    let result = match input {
                        Input::Text(bytes) => login.write_all(&bytes),
                        Input::Key(key, app_cursor, win32) => login.key(key, app_cursor, win32),
                    };
                    if result.and_then(|_| login.flush()).is_err() {
                        input_wake.notify();
                        break;
                    }
                }
            })?;
        let output_wake = wake.clone();
        let output_trace = trace.clone();
        let output_recipe = recipe.clone();
        #[cfg(unix)]
        let gui_pty = self.startup.gui.enabled().then(|| Arc::downgrade(&owned));
        std::thread::Builder::new()
            .name("remote-login-output".into())
            .spawn(move || {
                let io = ScriptIo {
                    #[cfg(unix)]
                    gui_pty,
                    reader: Box::new(reader),
                    writer,
                    output,
                    wake: output_wake.clone(),
                    attached,
                    trace: output_trace,
                    seen: Vec::new(),
                };
                let result = work(io, &output_recipe);
                let _ = ready.send(result);
                output_wake.notify();
            })?;
        let exit_wake = wake.clone();
        std::thread::Builder::new()
            .name("remote-login-exit".into())
            .spawn(move || {
                let status = child.wait();
                let origin = if termination.load(Ordering::Acquire) {
                    " (local cleanup requested)"
                } else {
                    ""
                };
                #[cfg(windows)]
                let source = "Local helper exit";
                #[cfg(not(windows))]
                let source = "Transport exit";
                trace.event(
                    source,
                    &match status {
                        Ok(status) => format!("{status}; exit code {}{origin}", status.exit_code()),
                        Err(error) => format!("Could not wait for transport: {error}{origin}"),
                    },
                );
                #[cfg(windows)]
                if let Some(job) = waiting_job {
                    console::terminate_job(&job);
                }
                exit_wake.notify();
            })?;
        Ok(Session {
            owned,
            incoming,
            endpoint,
            keys,
            wake,
            recipe: Some(recipe),
        })
    }
}

/// Marks a line from a remote script. It is an OSC sequence, which the
/// sign-in terminal ignores, so the user never sees it.
const MARK: &[u8] = b"\x1b]5379;VTCU;";
const MARK_END: u8 = 0x07;
/// Keep at most this much unmatched output while looking for a mark.
const MAX_SEEN: usize = 64 * 1024;

/// The transport of a running remote command, used by its worker thread.
pub(crate) struct ScriptIo {
    #[cfg(unix)]
    gui_pty: Option<std::sync::Weak<Process>>,
    reader: Box<dyn Read + Send>,
    writer: SharedWriter,
    output: mpsc::SyncSender<Vec<u8>>,
    wake: UiWake,
    attached: Arc<AtomicBool>,
    trace: super::diagnostics::Attempt,
    /// Output since the last mark, searched for the next one.
    seen: Vec<u8>,
}

impl ScriptIo {
    /// Printed by a POSIX shell script; `name` and `value` must not contain
    /// BEL.
    pub(crate) fn mark_command(name: &str, value: &str) -> String {
        format!("printf '\\033]5379;VTCU;{name};%s\\007' {value}")
    }

    /// Wait for the next mark, showing everything else. Returns its name and
    /// value.
    pub(crate) fn next_mark(&mut self) -> Result<(String, String), String> {
        let mut buffer = [0; 4096];
        loop {
            if let Some(mark) = take_mark(&mut self.seen) {
                return Ok(mark);
            }
            let count = self
                .reader
                .read(&mut buffer)
                .map_err(|error| format!("SSH output failed: {error}"))?;
            if count == 0 {
                self.trace.output("Transport output", &self.seen);
                return Err("The SSH session ended before the command finished".into());
            }
            let bytes = &buffer[..count];
            self.trace.output("Transport output", bytes);
            self.seen.extend_from_slice(bytes);
            if self.seen.len() > MAX_SEEN {
                let keep = self.seen.len() - MAX_SEEN / 2;
                self.seen.drain(..keep);
            }
            self.output
                .send(bytes.to_vec())
                .map_err(|_| "The command was cancelled".to_string())?;
            self.wake.notify();
        }
    }

    /// Wait for a mark called `name`.
    pub(crate) fn expect(&mut self, name: &str) -> Result<String, String> {
        let (found, value) = self.next_mark()?;
        if found == name {
            Ok(value)
        } else {
            Err(format!("Unexpected reply from the server: {found}"))
        }
    }

    /// Send data to the command. The user's keys stop reaching it, so they
    /// cannot mix with the data.
    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.attached.store(true, Ordering::Release);
        self.writer
            .write_all(bytes)
            .and_then(|()| self.writer.flush())
            .map_err(|error| format!("Could not send data over SSH: {error}"))
    }
}

/// Remove everything up to the first complete mark and return it.
fn take_mark(seen: &mut Vec<u8>) -> Option<(String, String)> {
    let start = seen.windows(MARK.len()).position(|window| window == MARK)?;
    let body = start + MARK.len();
    let end = body + seen[body..].iter().position(|&byte| byte == MARK_END)?;
    let text = String::from_utf8_lossy(&seen[body..end]).into_owned();
    seen.drain(..=end);
    let (name, value) = text.split_once(';').unwrap_or((&text, ""));
    Some((name.to_owned(), value.to_owned()))
}

pub(crate) struct Process {
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    pub(crate) trace: super::diagnostics::Attempt,
    termination: Arc<AtomicBool>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}
impl Process {
    pub(crate) fn terminate(&self) {
        if !self.termination.swap(true, Ordering::AcqRel) {
            self.trace
                .event("Local cleanup", "Stopping the owned SSH/job transport");
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            console::terminate_job(job);
        }
        // No wait for SSH, its PTY writer, or an acknowledgement on a dead link.
        if let Ok(mut killer) = self.killer.try_lock() {
            let _ = killer.kill();
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if !self.termination.swap(true, Ordering::AcqRel) {
            self.trace.event("Local cleanup", "Transport owner closed");
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            console::terminate_job(job);
        }
        if let Ok(killer) = self.killer.get_mut() {
            let _ = killer.kill();
        }
    }
}

#[derive(Clone)]
struct SharedWriter(Arc<Mutex<Box<dyn LoginWriter>>>);
impl Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().protocol().write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.lock().unwrap().protocol().flush()
    }
}

// With ssh -T the local login PTY may still echo input. An echo can
// interrupt a server record mid-line, even with separate direction tags.
// Change only the owned PTY, and only after the login prompts have ended.
#[cfg(unix)]
fn stop_protocol_echo(master: &dyn portable_pty::MasterPty) -> io::Result<()> {
    let fd = master
        .as_raw_fd()
        .ok_or_else(|| io::Error::other("Missing login PTY"))?;
    // SAFETY: master owns fd throughout, and tcgetattr initializes the
    // termios structure before we read it or pass it back to tcsetattr.
    unsafe {
        let mut mode = std::mem::MaybeUninit::uninit();
        if libc::tcgetattr(fd, mode.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut mode = mode.assume_init();
        mode.c_lflag &= !(libc::ECHO | libc::ECHONL);
        if libc::tcsetattr(fd, libc::TCSANOW, &mode) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn discover(io: ScriptIo) -> io::Result<client::Client> {
    let ScriptIo {
        mut reader,
        writer,
        output,
        wake,
        attached,
        trace,
        ..
    } = io;
    let mut buffer = [0; 4096];
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let len = match reader.read(&mut buffer) {
            Ok(len) => len,
            Err(error) => {
                trace.output("Transport output", &line);
                return Err(error);
            }
        };
        if len == 0 {
            trace.output("Transport output", &line);
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "SSH session ended before the headless service started",
            ));
        }
        for (index, &byte) in buffer[..len].iter().enumerate() {
            if !oversized {
                line.push(byte);
            }
            if line.len() > wire::MAX_LINE {
                line.clear();
                oversized = true;
            }
            if byte == b'\n' {
                if !oversized && let Some(hello) = client::Client::parse_hello(&line)? {
                    trace.event(
                        "Handshake",
                        &format!(
                            "Headless {} (protocol {}), workspace {}",
                            hello.app_version, hello.version, hello.root_uri
                        ),
                    );
                    attached.store(true, Ordering::Release);
                    #[cfg(unix)]
                    if let Some(process) = io.gui_pty.and_then(|pty| pty.upgrade()) {
                        stop_protocol_echo(&**process.master.lock().unwrap())?;
                    }
                    let remainder = io::Cursor::new(buffer[index + 1..len].to_vec()).chain(reader);
                    return client::Client::attach_with_diagnostics(
                        BufReader::new(remainder),
                        writer,
                        hello,
                        Some(trace.clone()),
                    );
                }
                if !oversized {
                    trace.output("Transport output", &line);
                }
                line.clear();
                oversized = false;
            }
        }
        output
            .send(buffer[..len].to_vec())
            .map_err(|_| io::Error::other("Remote setup cancelled"))?;
        wake.notify();
    }
}

/// An SSH transport during sign-in, and the worker that reads its output.
pub(crate) struct Session<T> {
    owned: Arc<Process>,
    incoming: mpsc::Receiver<Vec<u8>>,
    endpoint: mpsc::Receiver<T>,
    keys: mpsc::SyncSender<Input>,
    wake: UiWake,
    recipe: Option<Arc<Recipe>>,
}
/// Connects to a headless service.
pub(crate) type Setup = Session<io::Result<workspace::Workspace>>;
/// Runs a remote command. The result is its success or failure message.
pub(crate) type Script = Session<Result<String, String>>;

impl Script {
    pub(crate) fn poll_result(&self) -> Option<Result<String, String>> {
        match self.endpoint.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("The remote command stopped".into())),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
    pub(crate) fn log(&self) -> String {
        self.owned.trace.log.report()
    }
}

impl<T> Session<T> {
    pub(crate) fn diagnostics(&self) -> super::diagnostics::Log {
        self.owned.trace.log.clone()
    }
    pub(crate) fn take_output(&self) -> Option<Vec<u8>> {
        self.incoming.try_recv().ok()
    }
    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.owned
            .master
            .lock()
            .unwrap()
            .resize(portable_pty::PtySize {
                cols: cols.max(2),
                rows: rows.max(2),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(io::Error::other)
    }
    pub(crate) fn send_key(
        &self,
        key: crossterm::event::KeyEvent,
        grid: &crate::terminal::TermGrid,
    ) -> io::Result<()> {
        self.keys
            .try_send(Input::Key(
                key,
                grid.application_cursor_keys,
                grid.win32_input_mode,
            ))
            .map_err(io::Error::other)
    }
    pub(crate) fn send_paste(&self, text: &str, bracketed: bool) -> io::Result<()> {
        let bytes = if bracketed {
            format!("\x1b[200~{text}\x1b[201~").into_bytes()
        } else {
            text.as_bytes().to_vec()
        };
        self.keys
            .try_send(Input::Text(bytes))
            .map_err(io::Error::other)
    }
    pub(crate) fn terminate(&self) {
        self.owned.terminate();
    }
}

impl Setup {
    pub(crate) fn poll_workspace(&self) -> Option<io::Result<workspace::Workspace>> {
        match self.endpoint.try_recv() {
            Ok(workspace) => Some(
                workspace
                    .map(|mut workspace| {
                        workspace.connection = Some(self.owned.clone());
                        workspace.recipe = self.recipe.clone();
                        workspace
                    })
                    // A mismatch keeps its type: the UI offers a server update.
                    .map_err(|error| match client::Mismatch::of(&error) {
                        Some(_) => error,
                        None => self.owned.trace.error(error),
                    }),
            ),
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("Remote setup worker stopped")))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
    #[cfg(test)]
    pub(crate) fn workspace_for_test(self) -> io::Result<workspace::Workspace> {
        let start = std::time::Instant::now();
        loop {
            for _ in self.incoming.try_iter() {}
            if let Some(workspace) = self.poll_workspace() {
                return workspace;
            }
            if start.elapsed() > std::time::Duration::from_secs(60) {
                return Err(io::Error::other("Setup timed out"));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[cfg(test)]
    pub(crate) fn endpoint_for_test(self) -> io::Result<(client::Client, Arc<Process>)> {
        let start = std::time::Instant::now();
        loop {
            for _ in self.incoming.try_iter() {}
            match self
                .endpoint
                .recv_timeout(std::time::Duration::from_millis(50))
            {
                Ok(workspace) => return Ok((workspace?.client, self.owned)),
                Err(mpsc::RecvTimeoutError::Timeout)
                    if start.elapsed() < std::time::Duration::from_secs(60) => {}
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "Headless setup timed out: {error}"
                    )));
                }
            }
        }
    }
    #[cfg(all(test, windows))]
    pub(crate) fn type_for_test(&self, text: &str) -> io::Result<()> {
        self.keys
            .try_send(Input::Text(text.as_bytes().to_vec()))
            .map_err(io::Error::other)
    }
    #[cfg(all(test, windows))]
    pub(crate) fn wait_prompt_for_test(&self, text: &str) -> io::Result<()> {
        let start = std::time::Instant::now();
        let mut seen = Vec::new();
        loop {
            match self
                .incoming
                .recv_timeout(std::time::Duration::from_millis(50))
            {
                Ok(bytes) => {
                    seen.extend_from_slice(&bytes);
                    if String::from_utf8_lossy(&seen).contains(text) {
                        return Ok(());
                    }
                    if seen.len() > 128 * 1024 {
                        seen.drain(..64 * 1024);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                    if start.elapsed() < std::time::Duration::from_secs(20) => {}
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "SSH prompt did not arrive: {error}"
                    )));
                }
            }
        }
    }
    pub(crate) fn wait<B: ratatui::backend::Backend>(
        self,
        terminal: &mut ratatui::Terminal<B>,
        events: &mut TerminalEventPump,
        colors: &crate::app_theme::ThemeColors,
    ) -> io::Result<Option<workspace::Workspace>> {
        let size = terminal.get_frame().area().as_size();
        let mut grid = crate::terminal::TermGrid::new(
            size.width as usize,
            size.height.saturating_sub(2).max(2) as usize,
        );
        let mut parser = vte::Parser::new();
        let mut rows = crate::ui_terminal_rows::RowCache::default();
        let mut dirty = true;
        let mut has_output = false;
        loop {
            let observed = self.wake.generation();
            match self.poll_workspace() {
                Some(Ok(workspace)) => {
                    return Ok(Some(workspace));
                }
                Some(Err(error)) => {
                    // This screen has no workbench to run the update in.
                    let hint = if client::Mismatch::of(&error)
                        .is_some_and(|hello| super::update::is_older(&hello.app_version))
                    {
                        "\n\nRun vtcode --update on the server, or connect from the Remote Explorer in VTCode, which can update it for you."
                    } else {
                        ""
                    };
                    return Err(io::Error::new(
                        error.kind(),
                        format!("{error}{hint}\n\n{}", self.owned.trace.log.report()),
                    ));
                }
                None => {}
            }
            let mut output_count = 0;
            for _ in 0..16 {
                let Ok(bytes) = self.incoming.try_recv() else {
                    break;
                };
                for byte in bytes {
                    parser.advance(&mut grid, byte);
                }
                output_count += 1;
                dirty = true;
            }
            if !has_output && output_count > 0 {
                has_output = grid
                    .cells
                    .iter()
                    .flatten()
                    .any(|cell| !cell.ch.is_whitespace());
            }
            let mut input_count = 0;
            for _ in 0..64 {
                let Some(event) = events.try_recv()? else {
                    break;
                };
                if let Some(size) = crate::terminal_output::apply_resize(terminal, &event)
                    .map_err(|error| io::Error::other(error.to_string()))?
                {
                    grid.resize(
                        size.width.max(2) as usize,
                        size.height.saturating_sub(2).max(2) as usize,
                    );
                    self.owned
                        .master
                        .lock()
                        .unwrap()
                        .resize(portable_pty::PtySize {
                            cols: size.width.max(2),
                            rows: size.height.saturating_sub(2).max(2),
                            pixel_width: 0,
                            pixel_height: 0,
                        })
                        .map_err(io::Error::other)?;
                    dirty = true;
                }
                input_count += 1;
                match event {
                    Event::Key(key)
                        if key.code == KeyCode::Esc && key.modifiers == KeyModifiers::NONE =>
                    {
                        return Ok(None);
                    }
                    Event::Key(key) => {
                        self.keys.try_send(Input::Key(key, grid.application_cursor_keys, grid.win32_input_mode)).map_err(|_| io::Error::other("Login input is congested; connection cancelled without starting the editor"))?;
                    }
                    Event::Paste(text) => {
                        let bytes = if grid.bracketed_paste {
                            format!("\x1b[200~{text}\x1b[201~").into_bytes()
                        } else {
                            text.into_bytes()
                        };
                        self.keys
                            .try_send(Input::Text(bytes))
                            .map_err(|_| io::Error::other("Login paste queue is full"))?;
                    }
                    Event::Resize(..) => {}
                    _ => {}
                }
            }
            if dirty {
                terminal
                    .draw(|frame| draw_setup(frame, &grid, has_output, colors, &mut rows))
                    .map_err(|e| io::Error::other(e.to_string()))?;
                dirty = false;
            }
            // Reaching a drain budget can leave data queued from before
            // `observed`. Its producer has already notified us: waiting again
            // would freeze the shell until an unrelated key/output arrives.
            // Give each queue another turn without adding an idle timer.
            if output_count < 16 && input_count < 64 {
                self.wake.wait_for_change(observed, None);
            }
        }
    }
}

fn draw_setup(
    frame: &mut ratatui::Frame,
    grid: &crate::terminal::TermGrid,
    has_output: bool,
    colors: &crate::app_theme::ThemeColors,
    rows: &mut crate::ui_terminal_rows::RowCache,
) {
    use ratatui::{layout::Rect, style::Style, widgets::Paragraph};
    let area = frame.area();
    frame.buffer_mut().set_style(
        area,
        Style::default()
            .fg(colors.ui.fg_terminal)
            .bg(colors.ui.bg_terminal),
    );
    frame.render_widget(
        Paragraph::new("Remote connection · Esc to cancel").style(
            Style::default()
                .fg(colors.ui.fg_title)
                .bg(colors.ui.bg_title),
        ),
        Rect::new(area.x, area.y, area.width, 1),
    );
    rows.paint(
        frame.buffer_mut(),
        grid,
        Rect::new(
            area.x,
            area.y.saturating_add(1),
            area.width,
            area.height.saturating_sub(2),
        ),
        &colors.ui,
    );
    if !has_output && area.height > 3 {
        frame.render_widget(
            Paragraph::new(
                "Waiting for connection output…\nSSH authentication and remote launch messages appear here.\nThe service uses this SSH connection; no second terminal is needed.",
            )
            .style(Style::default().fg(colors.ui.description_color(colors.ui.bg_terminal)).bg(colors.ui.bg_terminal))
            .wrap(ratatui::widgets::Wrap { trim: false }),
            Rect::new(
                area.x,
                area.y.saturating_add(2),
                area.width,
                area.height.saturating_sub(3),
            ),
        );
    }
    frame.render_widget(
        Paragraph::new("Use this window for SSH authentication · Waiting for remote workspace")
            .style(
                Style::default()
                    .fg(colors.fg_statusbar)
                    .bg(colors.bg_statusbar),
            ),
        Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1),
    );
    if area.height > 2 && grid.cursor_visible {
        frame.set_cursor_position((
            grid.cursor_col.min(area.width.saturating_sub(1) as usize) as u16,
            (grid.cursor_row as u16)
                .saturating_add(1)
                .min(area.bottom().saturating_sub(2)),
        ));
    }
}

#[cfg(test)]
#[path = "remote_launch_tests.rs"]
mod tests;
