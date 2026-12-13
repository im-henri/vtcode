//! Update VTCode on an SSH server to the version running here.
//!
//! The handshake already tells the client the server's version. To update,
//! the client runs `vtcode --update` on the server over a second SSH session.
//! If the server cannot download it, for example without internet access,
//! the client downloads the release, checks its signature, and sends it over
//! SSH. The server checks its hash, unpacks it and runs the new build with
//! `--install-over`, which checks it again and replaces the old executable
//! the same way an update does. See docs/remote.md.
use super::{
    Hello,
    launch::{Launch, Script, ScriptIo},
};
use crate::{
    cli::RemoteStartup,
    install,
    update::{
        self, apply,
        manifest::{Package, Release},
        source::Source,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::{self, Read},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
};

/// Bytes of the archive per line of base64. Lines keep a terminal on the
/// server happy even if it could not be put in raw mode.
const LINE_BYTES: usize = 57;

/// How to reach a server and which VTCode it runs.
#[derive(Clone)]
pub(crate) struct Server {
    /// For the user: the saved target's name or the SSH host.
    pub name: String,
    launch: Launch,
    /// A path to the executable, for tests. Otherwise the target's install
    /// directory or the server's PATH decides.
    executable: String,
    /// The server's version. Empty if it did not say.
    pub version: String,
}

/// What a running update is doing, for its progress bar.
#[derive(Default)]
pub(crate) struct Progress {
    step: AtomicU8,
    percent: AtomicU8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Signing in, or the server is working.
    Remote,
    Downloading,
    Sending,
    /// SSH reads the release from a file; there is no percentage.
    #[cfg_attr(not(windows), allow(dead_code))]
    SendingFile,
}

impl Progress {
    pub(crate) fn get(&self) -> (Step, u8) {
        let step = match self.step.load(Ordering::Acquire) {
            1 => Step::Downloading,
            2 => Step::Sending,
            3 => Step::SendingFile,
            _ => Step::Remote,
        };
        (step, self.percent.load(Ordering::Acquire))
    }

    pub(crate) fn set(&self, step: Step, percent: u8) {
        self.percent.store(percent, Ordering::Release);
        self.step.store(step as u8, Ordering::Release);
    }
}

impl Server {
    pub(crate) fn new(name: String, launch: Launch, hello: &Hello) -> Self {
        Self {
            name,
            launch,
            executable: String::new(),
            version: hello.app_version.clone(),
        }
    }

    /// The server runs an older VTCode than this one, or did not say which.
    pub(crate) fn is_older(&self) -> bool {
        is_older(&self.version)
    }

    pub(crate) fn host(&self) -> String {
        self.launch.host().unwrap_or_else(|| self.name.clone())
    }

    /// The executable to update, quoted for the server's shell.
    fn executable_word(&self) -> String {
        if self.executable.is_empty() {
            self.launch.startup().executable()
        } else {
            crate::cli::quote_remote_path(&self.executable)
        }
    }

    /// A POSIX shell script for the server. It runs through the target's
    /// startup shell, which may set up PATH, but never through its launch
    /// prefix: a job scheduler is for the editor's work, not for this.
    fn command(&self, script: &str) -> Result<String, String> {
        let command = format!("sh -c {}", shell_words::quote(script));
        startup_shell(self.launch.startup()).in_shell(command)
    }

    /// `vtcode --update` on the server. What the server says about its
    /// system is kept in `facts`, in case the release must be sent.
    pub(crate) fn start_update(
        &self,
        size: ratatui::layout::Size,
        wake: crate::background::UiWake,
        facts: Arc<Mutex<Option<Facts>>>,
    ) -> io::Result<Script> {
        let script = update_script(&self.executable_word());
        let command = self.command(&script).map_err(io::Error::other)?;
        self.launch
            .with_remote_command(command)
            .start_script(size, wake, move |io| {
                let (executable, found) = read_facts(io)?;
                if !executable.is_empty() {
                    *facts.lock().unwrap_or_else(|error| error.into_inner()) = Some(found);
                }
                let status = io.expect("DONE")?;
                let version = io.expect("VERSION")?;
                finish_remote_update(&status, version.trim())
            })
    }

    /// Download the release here and send it to the server. `facts` come
    /// from the update attempt; without them the server reports them first.
    pub(crate) fn start_upload(
        &self,
        size: ratatui::layout::Size,
        wake: crate::background::UiWake,
        progress: Arc<Progress>,
        facts: Option<Facts>,
    ) -> io::Result<Script> {
        let script = upload_script(&self.executable_word());
        let command = self.command(&script).map_err(io::Error::other)?;
        let launch = self.launch.with_remote_command(command);
        let known = self.version.clone();
        // Console input carries only about 150 KB/s on Windows, so SSH reads
        // the release from a file there, without a remote terminal.
        #[cfg(windows)]
        if let Some(facts) = &facts
            && let Download::Ready(ready) =
                download(facts, &known, &progress, &wake).map_err(io::Error::other)?
        {
            let payload = ready.write_payload().map_err(io::Error::other)?;
            progress.set(Step::SendingFile, 0);
            wake.notify();
            return launch
                .with_stdin_file(payload)
                .start_script(size, wake.clone(), move |io| {
                    read_facts(io)?;
                    io.expect("READY")?;
                    let status = io.expect("DONE")?;
                    installed(&status, &ready.release.version)
                });
        }
        let _ = facts; // Other systems learn them in the same session.
        launch.start_script(size, wake.clone(), move |io| {
            upload(io, &known, &progress, &wake)
        })
    }
}

/// Only the startup shell, without the folder or scheduler.
fn startup_shell(startup: &RemoteStartup) -> RemoteStartup {
    RemoteStartup {
        shell: startup.shell.clone(),
        ..Default::default()
    }
}

pub(crate) fn is_older(version: &str) -> bool {
    match (
        semver::Version::parse(version),
        semver::Version::parse(install::VERSION),
    ) {
        (Ok(remote), Ok(local)) => remote < local,
        // Older services did not report their version.
        (Err(_), _) => version.is_empty(),
        (Ok(_), Err(_)) => false,
    }
}

/// Find the executable and report it, its release target and the system.
fn about_script(executable: &str) -> String {
    let mark = ScriptIo::mark_command;
    format!(
        "exe={executable}\n\
         case $exe in */*) ;; *) exe=$(command -v \"$exe\") ;; esac\n\
         {}\n\
         {}\n\
         {}\n",
        mark("EXE", "\"$exe\""),
        mark(
            "SELF",
            "\"$(\"$exe\" --update-self-test </dev/null 2>/dev/null | head -n 1)\""
        ),
        mark(
            "SYSTEM",
            "\"$(uname -sm 2>/dev/null)/$(getconf GNU_LIBC_VERSION 2>/dev/null)\""
        ),
    )
}

fn update_script(executable: &str) -> String {
    format!(
        "{}\
         \"$exe\" --update\n\
         status=$?\n\
         {}\n\
         {}\n",
        about_script(executable),
        ScriptIo::mark_command("DONE", "\"$status\""),
        ScriptIo::mark_command("VERSION", "\"$(\"$exe\" --version 2>/dev/null)\""),
    )
}

/// Read what [`about_script`] reports: the executable and the facts.
fn read_facts(io: &mut ScriptIo) -> Result<(String, Facts), String> {
    let executable = io.expect("EXE")?;
    let self_test = io.expect("SELF")?;
    let system = io.expect("SYSTEM")?;
    Ok((executable, Facts::parse(&self_test, &system)))
}

fn finish_remote_update(status: &str, version: &str) -> Result<String, String> {
    let version = version.strip_prefix("vtcode ").unwrap_or(version);
    if status.trim() != "0" {
        return Err(format!(
            "The server could not update itself (exit status {}).",
            status.trim()
        ));
    }
    if is_older(version) {
        return Err(format!(
            "The server has VTCode {version}, the newest release it found. This computer has {}.",
            install::VERSION
        ));
    }
    Ok(format!("The server now has VTCode {version}."))
}

/// Receives the release on the server. It reports what it runs on, reads a
/// length-prefixed header, the signed release information and the archive, then
/// installs it. Every failure ends with a DONE mark, so the client never
/// waits for nothing.
fn upload_script(executable: &str) -> String {
    let mark = ScriptIo::mark_command;
    let fail = |message: &str| {
        format!(
            "{{ stty sane 2>/dev/null; echo {}; {}; exit 1; }}",
            shell_words::quote(message),
            mark("DONE", "1")
        )
    };
    format!(
        "{about}\
         dir=$(mktemp -d \"${{TMPDIR:-/tmp}}/vtcode-update.XXXXXX\") || {no_dir}\n\
         trap 'rm -rf \"$dir\"' EXIT\n\
         stty raw -echo 2>/dev/null\n\
         {ready}\n\
         length=$(head -c 8) || {no_header}\n\
         header=$(head -c \"$length\") || {no_header}\n\
         set -- $header\n\
         [ \"$#\" = 4 ] || {no_header}\n\
         head -c \"$4\" | base64 -d > \"$dir/m\" || {bad_data}\n\
         head -c \"$1\" | base64 -d > \"$dir/a\" || {bad_data}\n\
         stty sane 2>/dev/null\n\
         printf '%s  %s\\n' \"$2\" \"$dir/a\" > \"$dir/sum\"\n\
         if command -v sha256sum >/dev/null 2>&1; then sha256sum -c \"$dir/sum\" >/dev/null 2>&1 || {bad_hash}\n\
         elif command -v shasum >/dev/null 2>&1; then shasum -a 256 -c \"$dir/sum\" >/dev/null 2>&1 || {bad_hash}\n\
         else {no_hash}\n\
         fi\n\
         tar -xzf \"$dir/a\" -C \"$dir\" \"$3/vtcode\" || {no_tar}\n\
         \"$dir/$3/vtcode\" --install-over \"$exe\" \"$dir/m\" \"$dir/a\"\n\
         status=$?\n\
         {done}\n",
        about = about_script(executable),
        no_dir = fail("Could not create a temporary folder on the server."),
        ready = mark("READY", "ok"),
        no_header = fail("The release did not arrive."),
        bad_data = fail("The release arrived damaged."),
        bad_hash = fail("The release arrived damaged."),
        no_hash = fail("The server has neither sha256sum nor shasum to check the release."),
        no_tar = fail("Could not unpack the release with tar on the server."),
        done = mark("DONE", "\"$status\""),
    )
}

/// What the server reports about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Facts {
    /// The executable's version, if it reported one.
    version: String,
    /// The release target, from `--update-self-test` (0.10.1 and later).
    target: Option<String>,
    /// `uname -sm`, such as "Linux x86_64".
    system: String,
    /// `getconf GNU_LIBC_VERSION`, such as "glibc 2.35".
    libc: String,
}

impl Facts {
    fn parse(self_test: &str, system: &str) -> Self {
        let mut words = self_test.split_whitespace();
        let (version, target) = match (words.next(), words.next(), words.next()) {
            (Some("vtcode-self-test"), Some(version), target) => {
                (version.to_owned(), target.map(str::to_owned))
            }
            _ => Default::default(),
        };
        let (system, libc) = system.split_once('/').unwrap_or((system, ""));
        Self {
            version,
            target,
            system: system.trim().to_owned(),
            libc: libc.trim().to_owned(),
        }
    }

    /// Prefer the installed target, then use the host glibc for Linux archives
    /// when the server predates target reporting or its archive was renamed.
    fn package<'a>(&self, release: &'a Release) -> Result<(String, &'a Package), String> {
        if let Some(target) = &self.target {
            if let Some(package) = release.packages.get(target) {
                return Ok((target.clone(), package));
            }
            if linux_package_baseline(target).is_none() {
                return Err(format!(
                    "VTCode {} has no download for {target}",
                    release.version
                ));
            }
        }
        let unsupported = || {
            format!(
                "VTCode {} has no download for this server ({} {}).",
                release.version, self.system, self.libc
            )
        };
        if self.system != "Linux x86_64" {
            return Err(unsupported());
        }
        let glibc = self
            .libc
            .strip_prefix("glibc ")
            .and_then(parse_glibc)
            .ok_or_else(unsupported)?;
        release
            .packages
            .iter()
            .filter_map(|(target, package)| {
                let baseline =
                    linux_package_baseline(target).filter(|baseline| *baseline <= glibc)?;
                Some((baseline, target, package))
            })
            .max_by_key(|(baseline, _, _)| *baseline)
            .map(|(_, target, package)| (target.clone(), package))
            .ok_or_else(unsupported)
    }
}

fn linux_package_baseline(target: &str) -> Option<(u32, u32)> {
    if target == install::LINUX_PACKAGE_TARGET {
        Some((2, 28))
    } else {
        parse_glibc(target.strip_prefix("x86_64-unknown-linux-gnu-glibc-")?)
    }
}

fn parse_glibc(version: &str) -> Option<(u32, u32)> {
    let (major, minor) = version.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// The release to send: the one running here, or the latest if this build
/// was never released.
fn release_to_send(source: &Source) -> Result<(Release, Vec<u8>), String> {
    source
        .version(install::VERSION)
        .or_else(|_| source.latest())
}

/// The base64 length of `size` bytes, in lines of [`LINE_BYTES`].
fn encoded_len(size: u64) -> u64 {
    let line = LINE_BYTES as u64;
    let (lines, rest) = (size / line, size % line);
    lines * (line / 3 * 4 + 1)
        + if rest > 0 {
            rest.div_ceil(3) * 4 + 1
        } else {
            0
        }
}

fn upload(
    io: &mut ScriptIo,
    known: &str,
    progress: &Progress,
    wake: &crate::background::UiWake,
) -> Result<String, String> {
    let (executable, facts) = read_facts(io)?;
    if executable.is_empty() {
        return Err("VTCode was not found on the server.".into());
    }
    let ready = match download(&facts, known, progress, wake)? {
        Download::Current(message) => return Ok(message),
        Download::Ready(ready) => ready,
    };
    io.expect("READY")?;
    transfer(io, &ready.shipment(), &mut |percent| {
        progress.set(Step::Sending, percent);
        wake.notify();
    })?;
    progress.set(Step::Remote, 100);
    wake.notify();
    let status = io.expect("DONE")?;
    installed(&status, &ready.release.version)
}

fn installed(status: &str, version: &str) -> Result<String, String> {
    if status.trim() == "0" {
        Ok(format!(
            "Sent VTCode {version} from this computer and installed it on the server."
        ))
    } else {
        Err(format!(
            "The server could not install the release (exit status {}).",
            status.trim()
        ))
    }
}

enum Download {
    /// The server needs nothing; this says why.
    Current(String),
    Ready(Box<Ready>),
}

/// A downloaded and checked release for the server.
struct Ready {
    // Keep the downloaded archive alive through the SSH upload on every OS.
    _folder: tempfile::TempDir,
    archive: std::path::PathBuf,
    release: Release,
    package: Package,
    root: String,
    signed: Vec<u8>,
}

impl Ready {
    fn shipment(&self) -> Shipment<'_> {
        Shipment {
            archive: &self.archive,
            size: self.package.size,
            sha256: &self.package.sha256,
            root: &self.root,
            signed: &self.signed,
        }
    }

    /// Everything the upload script reads, in one file.
    #[cfg(windows)]
    fn write_payload(&self) -> Result<std::path::PathBuf, String> {
        use std::io::Write;
        let path = self._folder.path().join("payload");
        let mut file = std::io::BufWriter::new(
            std::fs::File::create(&path).map_err(|error| error.to_string())?,
        );
        encode(
            &self.shipment(),
            &mut |bytes| file.write_all(bytes).map_err(|error| error.to_string()),
            &mut |_| {},
        )?;
        file.flush().map_err(|error| error.to_string())?;
        Ok(path)
    }
}

/// Download the release for the server here, unless it is already as new.
fn download(
    facts: &Facts,
    known: &str,
    progress: &Progress,
    wake: &crate::background::UiWake,
) -> Result<Download, String> {
    progress.set(Step::Downloading, 0);
    wake.notify();
    let source = Source::new();
    let (release, signed) = release_to_send(&source)?;
    let current = if facts.version.is_empty() {
        known
    } else {
        &facts.version
    };
    if !current.is_empty() && !update::is_newer(&release, current) {
        return Ok(Download::Current(format!(
            "The server already has VTCode {current}, as new as {}.",
            release.version
        )));
    }
    let (target, package) = facts.package(&release)?;
    let package = package.clone();
    let folder = tempfile::tempdir().map_err(|error| error.to_string())?;
    let archive = folder.path().join(&package.archive);
    let mut shown = 0;
    source.download(&release, &package, &archive, &mut |received| {
        let percent = (received * 100 / package.size.max(1)) as u8;
        if percent != shown {
            shown = percent;
            progress.set(Step::Downloading, percent);
            wake.notify();
        }
        true
    })?;
    Ok(Download::Ready(Box::new(Ready {
        root: apply::archive_root(&release, &target),
        _folder: folder,
        archive,
        release,
        package,
        signed,
    })))
}

/// A checked release archive, ready to send.
struct Shipment<'a> {
    archive: &'a std::path::Path,
    size: u64,
    sha256: &'a str,
    /// The folder inside the archive.
    root: &'a str,
    /// The signed release information.
    signed: &'a [u8],
}

/// Send the release after the server's script said it is ready.
fn transfer(
    io: &mut ScriptIo,
    shipment: &Shipment,
    progress: &mut dyn FnMut(u8),
) -> Result<(), String> {
    encode(shipment, &mut |bytes| io.write(bytes), progress)
}

/// A shell's `read` can buffer bytes from the next part of a PTY upload,
/// leaving `head` waiting forever. Give every part an exact byte count so
/// only `head -c` reads stdin. The header length is eight decimal digits.
fn encode(
    shipment: &Shipment,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    progress: &mut dyn FnMut(u8),
) -> Result<(), String> {
    progress(0);
    let signed = STANDARD.encode(shipment.signed);
    let header = format!(
        "{} {} {} {}\n",
        encoded_len(shipment.size),
        shipment.sha256,
        shipment.root,
        signed.len() + 1
    );
    sink(format!("{:08}{header}{signed}\n", header.len()).as_bytes())?;
    let mut file = std::fs::File::open(shipment.archive).map_err(|error| error.to_string())?;
    let mut buffer = vec![0; LINE_BYTES * 1024];
    let mut sent = 0u64;
    loop {
        let count = read_full(&mut file, &mut buffer).map_err(|error| error.to_string())?;
        if count == 0 || sent >= shipment.size {
            break;
        }
        let count = count.min((shipment.size - sent) as usize);
        let mut text = String::with_capacity(count / 3 * 4 + count / LINE_BYTES + 8);
        for line in buffer[..count].chunks(LINE_BYTES) {
            STANDARD.encode_string(line, &mut text);
            text.push('\n');
        }
        sink(text.as_bytes())?;
        sent += count as u64;
        progress((sent * 100 / shipment.size.max(1)) as u8);
    }
    if sent != shipment.size {
        return Err("The downloaded release changed while it was sent".into());
    }
    Ok(())
}

/// Fill `buffer` unless the file ends first, so lines stay whole.
fn read_full(file: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..])? {
            0 => break,
            count => filled += count,
        }
    }
    Ok(filled)
}

#[cfg(test)]
#[path = "remote_update_tests.rs"]
mod tests;
