//! Restart VTCode in the same terminal, for example to finish an update.
//!
//! Unix replaces the process image, so the shell keeps waiting for the same
//! process. Windows cannot: if this process ended, the shell would return to
//! its prompt and compete with the new editor for input. There the first
//! process stays behind, releases everything it can and waits. A restarted
//! editor asks that waiting process to start the next one, so repeated
//! updates never build up a chain of waiting processes.
//!
//! The waiting process can be several versions older than the editor it
//! starts. Keep `--restarted FILE`, the exit code and optional file fields
//! compatible.
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

pub(crate) const FLAG: &str = "--restarted";
/// Asks the waiting process to start VTCode again. Only meaningful together
/// with a new restart file, so a crash with this code cannot cause a loop.
#[cfg(windows)]
const RESTART_EXIT_CODE: i32 = 0x5654_4352;
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// What the next process needs to reopen. Credentials never belong here:
/// remote connections sign in again.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Restart {
    /// The original command line, without the program and `--restarted`.
    #[serde(with = "os_strings")]
    pub args: Vec<OsString>,
    /// The folders that were open, which can differ from the command line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<crate::last_workspaces::Entry>,
    /// Restore the window without opening the original path again.
    #[serde(default)]
    pub restore_window: bool,
}

/// Arguments are bytes on Unix and UTF-16 on Windows, not always Unicode.
mod os_strings {
    use super::*;
    use serde::{Deserializer, Serializer};

    #[cfg(unix)]
    type Unit = u8;
    #[cfg(windows)]
    type Unit = u16;

    pub(super) fn serialize<S: Serializer>(
        values: &[OsString],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let encoded: Vec<Vec<Unit>> = values
            .iter()
            .map(|value| {
                #[cfg(unix)]
                return std::os::unix::ffi::OsStrExt::as_bytes(value.as_os_str()).to_vec();
                #[cfg(windows)]
                return std::os::windows::ffi::OsStrExt::encode_wide(value.as_os_str()).collect();
            })
            .collect();
        encoded.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<OsString>, D::Error> {
        Ok(Vec::<Vec<Unit>>::deserialize(deserializer)?
            .into_iter()
            .map(|value| {
                #[cfg(unix)]
                return std::os::unix::ffi::OsStringExt::from_vec(value);
                #[cfg(windows)]
                return std::os::windows::ffi::OsStringExt::from_wide(&value);
            })
            .collect())
    }
}

/// Where a waiting process expects restart files. Set only in processes it
/// started. Programs started by the editor must not inherit it, which rules
/// out an environment variable.
static WAITER: OnceLock<PathBuf> = OnceLock::new();

/// Take the restart record named on the command line. `Ok(None)` means this
/// is an ordinary launch.
pub(crate) fn take(args: &[OsString]) -> io::Result<Option<Restart>> {
    let [flag, path] = args else { return Ok(None) };
    if flag != FLAG {
        return Ok(None);
    }
    let path = PathBuf::from(path);
    if cfg!(windows) {
        let _ = WAITER.set(path.clone()); // Error OK: set at most once, at startup
    }
    let restart = read(&path)?;
    // Use it once: if this version crashes, the next launch is a normal one.
    std::fs::remove_file(&path)?;
    Ok(Some(restart))
}

fn read(path: &Path) -> io::Result<Restart> {
    let mut data = Vec::new();
    let (file, _) = crate::fs_ops::open_document_source(path, false)?;
    file.take(MAX_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("The restart record is too large"));
    }
    serde_json::from_slice(&data).map_err(io::Error::other)
}

/// Save the record before anything closes, so a full or read-only disk stops
/// the restart while the editor is still open.
pub(crate) fn prepare(folder: &Path, restart: &Restart) -> io::Result<PathBuf> {
    let path = match WAITER.get() {
        Some(path) => path.clone(),
        None => folder.join(format!("restart-{}.json", std::process::id())),
    };
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid restart record path"))?;
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&serde_json::to_vec(restart)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&path).map_err(|error| error.error)?;
    Ok(path)
}

/// Start VTCode again. The terminal must be restored and the editor dropped.
/// Returns only if VTCode could not start; `recover` gets one chance to put a
/// working executable back first.
pub(crate) fn run(record: &Path, recover: impl FnOnce() -> bool) -> io::Error {
    #[cfg(windows)]
    if WAITER.get().is_some() {
        std::process::exit(RESTART_EXIT_CODE);
    }
    #[cfg(windows)]
    let start = || -> io::Error {
        match windows::supervise(record) {
            Ok(code) => std::process::exit(code),
            Err(error) => error,
        }
    };
    #[cfg(unix)]
    let start = || -> io::Error {
        use std::os::unix::process::CommandExt;
        reap_children();
        command(record).exec()
    };
    let error = start();
    if recover() { start() } else { error }
}

/// Always the install path: after an update it holds the new version.
fn command(record: &Path) -> Command {
    let mut command = Command::new(crate::install::executable());
    command.arg(FLAG).arg(record);
    command
}

/// `exec` keeps this process's children. Nothing in the new image knows about
/// them, so collect those that already ended instead of leaving zombies.
#[cfg(unix)]
fn reap_children() {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    loop {
        // SAFETY: a null status is allowed, and WNOHANG never blocks. The
        // editor is gone, so nothing else is waiting for its children.
        match unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } {
            0 if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            pid if pid > 0 => {}
            _ => return,
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use windows_sys::Win32::System::{
        Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
        ProcessStatus::EmptyWorkingSet,
        Threading::{GetCurrentProcess, INFINITE, Sleep},
    };

    /// Both processes receive console events. The editor decides what they
    /// mean, and this one must outlive it. A handler is not inherited, unlike
    /// the process-wide "ignore Ctrl+C" setting.
    unsafe extern "system" fn control(event: u32) -> i32 {
        if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
            // Closing, signing out or shutting down: Windows ends this process
            // as soon as the handler returns, so wait while the editor saves.
            // Waiting stops when the editor exits or Windows times out.
            // SAFETY: Sleep has no preconditions.
            unsafe { Sleep(INFINITE) };
        }
        1
    }

    pub(super) fn supervise(record: &Path) -> io::Result<i32> {
        // SAFETY: the handler is a static function with the required ABI.
        if unsafe { SetConsoleCtrlHandler(Some(control), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        crossterm::event::release_windows_console_input()?;
        loop {
            let mut child = command(record).spawn()?;
            // SAFETY: the pseudo handle is always valid. Memory that is
            // needed again pages back in.
            unsafe { EmptyWorkingSet(GetCurrentProcess()) };
            let code = child.wait()?.code().unwrap_or(1);
            if code != RESTART_EXIT_CODE || !record.is_file() {
                return Ok(code);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_record_is_exact_and_used_once() {
        let folder = tempfile::tempdir().unwrap();
        let mut args: Vec<OsString> = ["--remote", "user@host", "", "café 🦀; \"x\""]
            .map(Into::into)
            .into();
        #[cfg(windows)]
        args.push(std::os::windows::ffi::OsStringExt::from_wide(&[
            0x61, 0xd800,
        ]));
        #[cfg(unix)]
        args.push(std::os::unix::ffi::OsStringExt::from_vec(vec![b'a', 0xff]));
        let restart = Restart {
            args,
            folders: None,
            restore_window: true,
        };
        let path = folder.path().join("updates/restart.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&restart).unwrap()).unwrap();
        assert_eq!(read(&path).unwrap(), restart);
    }

    #[test]
    fn ordinary_arguments_are_not_restart_records() {
        for args in [
            vec![],
            vec!["file"],
            vec![FLAG],
            vec![FLAG, "a", "b"],
            vec!["a", FLAG],
        ] {
            let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
            assert!(take(&args).unwrap().is_none(), "{args:?}");
        }
    }

    #[test]
    fn records_from_other_versions_can_have_missing_or_extra_fields() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("restart.json");
        std::fs::write(&path, r#"{"args": [], "future": {"a": 1}}"#).unwrap();
        assert_eq!(read(&path).unwrap(), Restart::default());
    }
}
