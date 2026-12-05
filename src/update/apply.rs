//! Put a verified executable in place, and take it back.
//!
//! The executable is the only file that decides which version runs, so one
//! rename is the whole update. The old executable first gets a second name
//! (a hard link), which keeps it available for running windows and rollback
//! without ever leaving the install path empty.
use super::{
    manifest::{self, Package, Release},
    source,
    store::Store,
};
use crate::{cli::UPDATE_SELF_TEST as SELF_TEST, install};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};
use vtcode::file_source::FileLock;

/// The first start of a new executable can wait for an antivirus scan.
const SELF_TEST_TIMEOUT: Duration = Duration::from_secs(90);
const RENAME_WAIT: Duration = Duration::from_secs(5);
/// Crashes of a new version before the previous one is restored.
const MAX_CRASHES: usize = 2;
const DOCUMENTS: [&str; 3] = ["README.md", "LICENSE", "THIRD_PARTY_NOTICES.md"];
const CONFIG: [&str; 5] = [
    "settings.json",
    ".vtcode/workspace-sets.json",
    ".vtcode/remote-targets.json",
    ".vtcode/last-workspaces.json",
    ".vtcode/extension-state.json",
];

/// What a build prints for [`SELF_TEST`].
pub(crate) fn self_description() -> String {
    describe(install::VERSION)
}

fn describe(version: &str) -> String {
    format!(
        "vtcode-self-test {version} {}",
        install::package_target().unwrap_or_default()
    )
}

/// Why this install cannot replace itself, in words that say what to do.
/// This only reads, except for one temporary file that is removed at once.
pub(crate) fn check_install(install: &Path, keys: &[Vec<u8>]) -> Result<(), String> {
    if !install::is_release() {
        return Err(if install::is_packaged() {
            "Preview builds do not update themselves. Download a release instead.".into()
        } else {
            "This VTCode was built from source. Update the source and build it again.".into()
        });
    }
    if install::package_target().is_none() {
        return Err("There are no VTCode downloads for this system. Build it from source.".into());
    }
    if keys.is_empty() {
        return Err(
            "This build cannot check update signatures. Download updates from the releases page."
                .into(),
        );
    }
    check_folder(install, install::executable())
}

/// The parts of [`check_install`] that depend on the install, not on this
/// build.
fn check_folder(install: &Path, executable: &Path) -> Result<(), String> {
    if let Some(reason) = disabled(install) {
        return Err(reason);
    }
    install::require_regular(executable).map_err(|error| error.to_string())?;
    check_ownership(install, executable)?;
    tempfile::Builder::new()
        .prefix(".vtcode-check-")
        .tempfile_in(install)
        .map_err(|error| {
            format!(
                "VTCode cannot write to its folder, {} ({error}). Ask whoever installed it to update it, or move VTCode to a folder you own.",
                install.display()
            )
        })?;
    Ok(())
}

/// For administrators and package maintainers.
pub(crate) fn disabled(install: &Path) -> Option<String> {
    if std::env::var_os("VTCODE_DISABLE_UPDATES").is_some_and(|value| !value.is_empty()) {
        return Some("Updates are turned off by VTCODE_DISABLE_UPDATES".into());
    }
    install
        .join("updates-disabled")
        .exists()
        .then(|| "Updates are turned off for this install by its updates-disabled file".into())
}

#[cfg(not(unix))]
fn check_ownership(_install: &Path, _executable: &Path) -> Result<(), String> {
    Ok(())
}

/// Replacing a file changes its owner and drops special permissions.
#[cfg(unix)]
fn check_ownership(install: &Path, executable: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    for path in [install, executable] {
        let metadata = path
            .metadata()
            .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
        if metadata.uid() != user {
            return Err(format!(
                "{} belongs to another user. Update VTCode as that user.",
                path.display()
            ));
        }
    }
    let mode = executable
        .metadata()
        .map_err(|error| error.to_string())?
        .mode();
    if mode & 0o6000 != 0 || has_capabilities(executable) {
        return Err(
            "The VTCode executable has special permissions that an update would remove. Update it manually."
                .into(),
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn has_capabilities(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: both strings are terminated; a null buffer of size 0 only asks
    // for the attribute's size.
    unsafe {
        libc::getxattr(
            path.as_ptr(),
            c"security.capability".as_ptr(),
            std::ptr::null_mut(),
            0,
        ) > 0
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn has_capabilities(_path: &Path) -> bool {
    false
}

/// Filesystems that other machines may be using. Locks may not reach them.
#[cfg(target_os = "linux")]
pub(crate) fn is_network(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return true;
    };
    // SAFETY: statfs is plain data, for which zeroes are valid.
    let mut info: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path is terminated and `info` is writable.
    if unsafe { libc::statfs(path.as_ptr(), &mut info) } != 0 {
        return true;
    }
    matches!(
        info.f_type as u32,
        0x6969          // NFS
        | 0x517b        // SMB
        | 0xff53_4d42   // CIFS
        | 0xfe53_4d42   // SMB2
        | 0x0102_1997   // 9P, including Windows drives in WSL
        | 0x6573_5546   // FUSE, including SSHFS
        | 0x5346_414f   // AFS
        | 0x00c3_6400   // Ceph
        | 0x0bd0_0bd3   // Lustre
        | 0x4750_4653 // GPFS
    )
}

#[cfg(windows)]
pub(crate) fn is_network(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return true;
    };
    match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
            // SAFETY: the root is a terminated UTF-16 string.
            unsafe {
                windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr())
                    == DRIVE_REMOTE
            }
        }
        _ => true,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn is_network(_path: &Path) -> bool {
    true
}

pub(crate) fn archive_root(release: &Release, target: &str) -> String {
    let archive = manifest::archive_name(&release.version, target);
    archive
        .trim_end_matches(".zip")
        .trim_end_matches(".tar.gz")
        .to_owned()
}

/// Unpack the new executable beside the current one, check it and run it
/// once. Nothing that is in use changes here.
pub(crate) fn stage(
    store: &Store,
    release: &Release,
    target: &str,
    package: &Package,
    archive: &Path,
) -> Result<(), String> {
    stage_for(
        store,
        release,
        target,
        package,
        archive,
        install::executable(),
    )
}

/// [`stage`] for the install whose executable is `current`.
fn stage_for(
    store: &Store,
    release: &Release,
    target: &str,
    package: &Package,
    archive: &Path,
    current: &Path,
) -> Result<(), String> {
    #[cfg(not(unix))]
    let _ = current; // Windows gives the new file the folder's permissions.
    let root = archive_root(release, target);
    let staged = store.staged(&release.version);
    let binary = format!("{root}/vtcode{}", std::env::consts::EXE_SUFFIX);
    let mut temporary = tempfile::Builder::new()
        .prefix(".vtcode-check-")
        .suffix(std::env::consts::EXE_SUFFIX)
        .tempfile_in(&store.install)
        .map_err(source::write_error)?;
    if !source::extract(archive, &binary, package.binary_size, &mut temporary)? {
        return Err("The update does not contain VTCode".into());
    }
    matches_package(temporary.as_file_mut(), package)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let current = current.metadata().map_err(|error| error.to_string())?;
        // Best effort: keep a shared group. The owner was already checked.
        let _ = std::os::unix::fs::fchown(temporary.as_file(), None, Some(current.gid()));
        let mode = (current.mode() & 0o777) | 0o500;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(source::write_error)?;
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(source::write_error)?;
    // Close the file first: a file that is open for writing cannot run.
    // `persist` also clears the Windows "temporary" attribute.
    let mut temporary = temporary.into_temp_path();
    let deadline = Instant::now() + RENAME_WAIT;
    while let Err(error) = temporary.persist(&staged) {
        if !is_locked(&error.error) || Instant::now() >= deadline {
            return Err(source::write_error(error.error));
        }
        temporary = error.path;
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Err(error) = self_test(&staged, &release.version, SELF_TEST_TIMEOUT) {
        let _ = std::fs::remove_file(&staged); // Error OK: cleaned up later
        return Err(error);
    }
    stage_documents(store, release, &root, archive);
    Ok(())
}

fn matches_package(file: &mut std::fs::File, package: &Package) -> Result<(), String> {
    const CHANGED: &str = "The new VTCode executable does not match the signed release";
    let size = file.metadata().map_err(|error| error.to_string())?.len();
    file.seek(SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    let hash = source::hash(file).map_err(|error| error.to_string())?;
    if size != package.binary_size || hash != package.binary_sha256 {
        return Err(CHANGED.into());
    }
    Ok(())
}

/// Run a build far enough to prove that it starts here: the right system
/// libraries, processor and security policy.
fn self_test(executable: &Path, version: &str, timeout: Duration) -> Result<(), String> {
    const BLOCKED: &str = "The new version could not start on this system, so nothing changed";
    let deadline = Instant::now() + timeout;
    let mut child = loop {
        let mut command = Command::new(executable);
        command
            .arg(SELF_TEST)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        match command.spawn() {
            Ok(child) => break child,
            // A process forked elsewhere in VTCode can briefly hold the file
            // open for writing; an antivirus scan can briefly lock it.
            Err(error)
                if (error.kind() == io::ErrorKind::ExecutableFileBusy || is_locked(&error))
                    && Instant::now() < deadline.min(Instant::now() + timeout / 2) =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(format!("{BLOCKED} ({error})")),
        }
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{BLOCKED} (it did not respond)"));
            }
            Err(error) => return Err(format!("{BLOCKED} ({error})")),
        }
    };
    let mut output = String::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout.take(4096).read_to_string(&mut output); // Error OK: compared below
    }
    if !status.success() || output.trim() != describe(version) {
        return Err(format!("{BLOCKED} ({status})"));
    }
    Ok(())
}

#[cfg(windows)]
fn is_locked(error: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED and ERROR_SHARING_VIOLATION
    matches!(error.raw_os_error(), Some(5 | 32))
}

#[cfg(not(windows))]
fn is_locked(_error: &io::Error) -> bool {
    false
}

fn retry<T>(mut action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = Instant::now() + RENAME_WAIT;
    loop {
        match action() {
            Err(error) if is_locked(&error) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Installed {
    Replaced,
    /// Another window already did it; a restart is all that is left.
    AlreadyReplaced,
}

/// Put the prepared version in place. An error means nothing changed.
pub(crate) fn install_ready(store: &Store, keys: &[Vec<u8>]) -> Result<Installed, String> {
    let _lock = store.lock(Duration::from_secs(10))?;
    if install::was_replaced() {
        return Ok(Installed::AlreadyReplaced);
    }
    check_install(&store.install, keys)?;
    let state = store.read();
    let (Some(version), Some(signed)) = (&state.ready, &state.ready_release) else {
        return Err("The update is no longer ready. Download it again.".into());
    };
    // Both the saved information and the file could have changed on disk
    // since the download.
    let release = manifest::verify(signed.as_bytes(), keys)?;
    let target = install::package_target().unwrap_or_default();
    let package = release
        .packages
        .get(&target)
        .filter(|_| release.version == *version && super::is_newer(&release, install::VERSION))
        .ok_or("The prepared update does not fit this VTCode. Check for updates again.")?;
    let staged = store.staged(version);
    let mut file = std::fs::File::open(&staged)
        .map_err(|error| format!("Cannot open the prepared update: {error}"))?;
    matches_package(&mut file, package)?;
    drop(file);
    // If this version is still on trial, its own exit must not end the new
    // version's trial.
    attempt_lock().take();
    put_in_place(store, version, install::executable(), install::VERSION)?;
    Ok(Installed::Replaced)
}

/// Replace `current`, which runs `current_version`, with the staged and
/// checked `version`. Call with [`Store::lock`]. An error means nothing
/// changed.
fn put_in_place(
    store: &Store,
    version: &str,
    current: &Path,
    current_version: &str,
) -> Result<(), String> {
    let staged = store.staged(version);
    let previous = store.read().previous;
    back_up_config(store, current_version);

    // Everything that can fail for lack of space or access comes before the
    // rename. Until then this record names a version that isn't running,
    // which makes it harmless.
    let trial = Trial {
        version: version.into(),
        previous: current_version.into(),
    };
    clear_trial(store);
    store
        .write_atomic(
            TRIAL,
            &serde_json::to_vec(&trial).map_err(|error| error.to_string())?,
        )
        .and_then(|()| store.update(|state| state.previous = Some(current_version.into())))
        .map_err(source::write_error)?;
    let backup = install::previous_executable(&store.install, current_version);
    if let Err(error) = replace(current, &staged, &backup) {
        clear_trial(store);
        let _ = store.update(|state| state.previous = previous); // Error OK: cleaned up later
        return Err(error);
    }
    // Error OK: the swap is done, and starting the new version corrects this.
    let _ = store.update(|state| {
        state.ready = None;
        state.ready_release = None;
        state.skipped.retain(|skipped| skipped != version);
    });
    refresh_documents(store, version);
    Ok(())
}

/// Install this build, which came from `archive`, over the VTCode at
/// `current`. A client that downloaded the release sends it over SSH for a
/// server that cannot reach GitHub, then runs this from the unpacked archive.
/// Returns what changed, for the user.
pub(crate) fn install_over(
    current: &Path,
    signed: &[u8],
    archive: &Path,
    keys: &[Vec<u8>],
) -> Result<String, String> {
    let release = manifest::verify(signed, keys)?;
    let target =
        install::package_target().ok_or("This VTCode build has no release for this system")?;
    let package = release
        .packages
        .get(&target)
        .filter(|_| release.version == install::VERSION)
        .ok_or("This VTCode build does not match the release it came with")?;
    let mut file = std::fs::File::open(archive)
        .map_err(|error| format!("Cannot open {}: {error}", archive.display()))?;
    let size = file.metadata().map_err(|error| error.to_string())?.len();
    if size != package.size || source::hash(&mut file).map_err(|e| e.to_string())? != package.sha256
    {
        return Err("The release archive does not match its signature".into());
    }
    drop(file);
    let current = std::path::absolute(current).map_err(|error| error.to_string())?;
    let folder = current
        .parent()
        .ok_or("The VTCode to update has no folder")?
        .to_path_buf();
    check_folder(&folder, &current)?;
    let current_version = installed_version(&current)?;
    if !super::is_newer(&release, &current_version) {
        return Ok(format!(
            "VTCode {current_version} is already as new as {}.",
            release.version
        ));
    }
    let store = Store::new(folder);
    let _lock = store.lock(Duration::from_secs(10))?;
    stage_for(&store, &release, &target, package, archive, &current)?;
    put_in_place(&store, &release.version, &current, &current_version)?;
    Ok(format!(
        "Updated VTCode {current_version} to {}.",
        release.version
    ))
}

/// The version that `executable --version` prints.
fn installed_version(executable: &Path) -> Result<String, String> {
    let output = Command::new(executable)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("Cannot run {}: {error}", executable.display()))?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .strip_prefix("vtcode ")
        .filter(|version| output.status.success() && semver::Version::parse(version).is_ok())
        .map(str::to_owned)
        .ok_or_else(|| format!("{} is not a VTCode release", executable.display()))
}

/// Replace `current` with `new`, keeping the old file as `backup`.
fn replace(current: &Path, new: &Path, backup: &Path) -> Result<(), String> {
    let failed = |error: io::Error| {
        format!("Could not replace VTCode ({error}). The current version is unchanged.")
    };
    let linked = prepare_backup(current, backup)?;
    let mut result = if linked {
        retry(|| std::fs::rename(new, current))
    } else if is_network(current) {
        // Without a link there is a moment with no executable, when another
        // machine may be starting it.
        return Err(
            "This network folder cannot replace VTCode safely. Update it manually while nobody is using it."
                .into(),
        );
    } else {
        move_aside(current, new, backup)
    };
    if linked && result.as_ref().is_err_and(is_locked) {
        // Older Windows versions refuse to replace a running executable even
        // when it has another name, but still allow it to be moved.
        let version = format!("{}-moved", install::VERSION);
        let moved = current.with_file_name(
            install::previous_executable(Path::new(""), &version)
                .file_name()
                .unwrap_or_default(),
        );
        result = move_aside(current, new, &moved);
    }
    result.map_err(failed)?;
    // Make the new name survive a power cut.
    #[cfg(unix)]
    if let Some(folder) = current.parent()
        && let Ok(folder) = std::fs::File::open(folder)
    {
        let _ = folder.sync_all(); // Error OK: some filesystems can't sync folders
    }
    Ok(())
}

/// `Ok(false)` means this filesystem has no hard links.
fn prepare_backup(current: &Path, backup: &Path) -> Result<bool, String> {
    if backup.exists() {
        let current_id = install::identity(current);
        let same_content = || -> io::Result<bool> {
            let mut current = std::fs::File::open(current)?;
            let mut backup = std::fs::File::open(backup)?;
            Ok(current.metadata()?.len() == backup.metadata()?.len()
                && source::hash(&mut current)? == source::hash(&mut backup)?)
        };
        // A running window may prevent removal, but then the version is the
        // same one and the file is as good as a new link.
        if (current_id.is_some() && install::identity(backup) == current_id)
            || same_content().unwrap_or(false)
        {
            return Ok(true);
        }
        std::fs::remove_file(backup).map_err(|error| {
            format!(
                "Could not replace the old backup {} ({error}). Close other VTCode windows and try again.",
                backup.display()
            )
        })?;
    }
    Ok(std::fs::hard_link(current, backup).is_ok())
}

/// The fallback leaves no executable for a moment. If the second step fails,
/// put the old one back.
fn move_aside(current: &Path, new: &Path, aside: &Path) -> io::Result<()> {
    retry(|| std::fs::rename(current, aside))?;
    let result = retry(|| std::fs::rename(new, current));
    if result.is_err() {
        retry(|| std::fs::rename(aside, current))?;
    }
    result
}

/// Put the previous version back. Returns its version number.
pub(crate) fn roll_back(store: &Store) -> Result<String, String> {
    let _lock = store.lock(Duration::from_secs(10))?;
    roll_back_locked(store)
}

fn roll_back_locked(store: &Store) -> Result<String, String> {
    if install::was_replaced() {
        return Err("VTCode was just replaced. Restart it and try again.".into());
    }
    if let Some(reason) = disabled(&store.install) {
        return Err(reason);
    }
    install::require_regular_executable().map_err(|error| error.to_string())?;
    check_ownership(&store.install, install::executable())?;
    let previous = store
        .read()
        .previous
        .filter(|version| semver::Version::parse(version).is_ok())
        .ok_or("There is no previous version to return to")?;
    let path = install::previous_executable(&store.install, &previous);
    if !path.is_file() {
        return Err(format!("The backup of VTCode {previous} is missing"));
    }
    self_test(&path, &previous, SELF_TEST_TIMEOUT)?;
    let backup = install::previous_executable(&store.install, install::VERSION);
    replace(install::executable(), &path, &backup)?;
    clear_trial(store);
    // Error OK: the older version is in place, whatever this records.
    let _ = store.update(|state| {
        state.previous = None;
        state.ready = None;
        state.ready_release = None;
        if !state
            .skipped
            .iter()
            .any(|skipped| skipped == install::VERSION)
        {
            state.skipped.push(install::VERSION.into());
        }
    });
    Ok(previous)
}

/// Undo [`install_ready`] when the new version could not even be started.
pub(crate) fn undo_install(store: &Store) -> bool {
    let Ok(_lock) = store.lock(Duration::from_secs(10)) else {
        return false;
    };
    let backup = install::previous_executable(&store.install, install::VERSION);
    if !install::was_replaced()
        || store.read().previous.as_deref() != Some(install::VERSION)
        || !backup.is_file()
        || retry(|| std::fs::rename(&backup, install::executable())).is_err()
    {
        return false;
    }
    clear_trial(store);
    let _ = store.update(|state| state.previous = None); // Error OK: cleaned up later
    true
}

const TRIAL: &str = "trial.json";
const ATTEMPT: &str = "attempt-";

#[derive(Debug, Serialize, Deserialize)]
struct Trial {
    version: String,
    previous: String,
}

/// Held until this version proves to work or the process ends. An attempt
/// file without a lock therefore belongs to a process that crashed.
static ATTEMPT_LOCK: Mutex<Option<FileLock>> = Mutex::new(None);

pub(crate) fn backup_pending(store: &Store) -> bool {
    store.folder.join(TRIAL).is_file() || store.read().previous.is_some()
}

/// Call at startup, before the editor opens. `Some(version)` means a new
/// version kept crashing and that previous version is back in place. Without
/// a recent update, this costs one failed file open.
pub(crate) fn begin_trial(store: &Store) -> Option<String> {
    if !store.folder.join(TRIAL).is_file() {
        return None;
    }
    let _lock = store.lock(Duration::from_secs(1)).ok()?;
    if !running_installed_copy() {
        return None;
    }
    let data = std::fs::read(store.folder.join(TRIAL)).ok()?;
    let trial = serde_json::from_slice::<Trial>(&data).ok();
    if trial.is_none_or(|trial| trial.version != install::VERSION) {
        // The installer stopped before swapping the executable.
        clear_trial(store);
        return None;
    }
    if crashed_attempts(store) >= MAX_CRASHES {
        let result = roll_back_locked(store);
        // After a failed rollback, stop trying on every start.
        clear_trial(store);
        return match result {
            Ok(previous) => {
                let message = format!(
                    "VTCode {} stopped unexpectedly, so {previous} was restored.",
                    install::VERSION
                );
                // Error OK: only the explanation would be missing.
                let _ = store.update(|state| state.message = Some(message));
                Some(previous)
            }
            Err(error) => {
                log_warn!("could not restore the previous version: {error}");
                None
            }
        };
    }
    if let Ok(file) = crate::fs_ops::open_lock_file(&attempt_path(store))
        && let Ok(lock) = FileLock::try_acquire(file)
    {
        *attempt_lock() = Some(lock);
    }
    None
}

fn attempt_path(store: &Store) -> PathBuf {
    store
        .folder
        .join(format!("{ATTEMPT}{}.lock", std::process::id()))
}

fn attempt_lock() -> std::sync::MutexGuard<'static, Option<FileLock>> {
    ATTEMPT_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn attempts(store: &Store) -> Vec<PathBuf> {
    std::fs::read_dir(&store.folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(ATTEMPT))
        .map(|entry| entry.path())
        .collect()
}

fn crashed_attempts(store: &Store) -> usize {
    attempts(store)
        .into_iter()
        .filter(|path| {
            crate::fs_ops::open_lock_file(path)
                .is_ok_and(|file| FileLock::try_acquire(file).is_ok())
        })
        .count()
}

// A window opened from the backup, or one overtaken by a later update,
// cannot confirm the executable currently installed.
fn running_installed_copy() -> bool {
    !install::was_replaced()
        && !install::executable().file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            name.starts_with(".vtcode-previous-") || name.starts_with(".vtcode-update-")
        })
}

/// Release this window's attempt without counting it as a crash.
pub(crate) fn cancel_trial(store: &Store) {
    if let Some(_attempt) = attempt_lock().take() {
        let _ = std::fs::remove_file(attempt_path(store)); // A later start cleans up leftovers.
    }
}

/// Confirm a healthy launch under the same lock as installation and rollback.
pub(crate) fn finish_trial(store: &Store) {
    if !backup_pending(store) {
        cancel_trial(store);
        return;
    }
    let Ok(_lock) = store.lock(Duration::from_secs(1)) else {
        cancel_trial(store);
        return;
    };
    cancel_trial(store);
    if !running_installed_copy() {
        return;
    }
    let previous = match std::fs::read(store.folder.join(TRIAL)) {
        Ok(data) => serde_json::from_slice::<Trial>(&data)
            .ok()
            .filter(|trial| trial.version == install::VERSION)
            .map(|trial| trial.previous),
        // Older updaters removed the confirmed trial but left the backup pinned.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            store.read().previous.filter(|previous| {
                semver::Version::parse(previous)
                    .ok()
                    .zip(semver::Version::parse(install::VERSION).ok())
                    .is_some_and(|(previous, running)| previous < running)
            })
        }
        Err(_) => None,
    };
    let Some(previous) = previous else { return };
    match store.update(|state| {
        if state.previous.as_ref() == Some(&previous) {
            state.previous = None;
        }
    }) {
        Ok(state) if state.previous.is_none() => {
            clear_trial(store);
            store.clean_up();
        }
        Ok(_) => {}
        Err(error) => log_warn!("could not finish the update trial: {error}"),
    }
}

fn clear_trial(store: &Store) {
    // Error OK throughout: leftovers are ignored or cleared at a later start.
    let _ = std::fs::remove_file(store.folder.join(TRIAL));
    for path in attempts(store) {
        let _ = std::fs::remove_file(path);
    }
}

/// Keep small settings files from before the update. They are only restored
/// by hand: newer ones may hold work that the old ones do not.
fn back_up_config(store: &Store, version: &str) {
    const PREFIX: &str = "config-before-";
    const MAX_BYTES: u64 = 16 * 1024 * 1024;
    // Error OK throughout: a missing copy must not block the update.
    for entry in std::fs::read_dir(&store.folder)
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry.file_name().to_string_lossy().starts_with(PREFIX) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let folder = store.folder.join(format!("{PREFIX}update-from-{version}"));
    let _ = std::fs::create_dir_all(&folder);
    for name in CONFIG {
        let path = store.install.join(name);
        if path
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_BYTES)
            && let Some(file_name) = path.file_name()
        {
            let _ = std::fs::copy(&path, folder.join(file_name));
        }
    }
}

fn documents_folder(store: &Store, version: &str) -> PathBuf {
    store.folder.join(format!("documents-{version}"))
}

fn stage_documents(store: &Store, release: &Release, root: &str, archive: &Path) {
    // Error OK throughout: these files do not affect how VTCode works.
    let folder = documents_folder(store, &release.version);
    let _ = std::fs::create_dir_all(&folder);
    for name in DOCUMENTS {
        let mut data = Vec::new();
        if source::extract(archive, &format!("{root}/{name}"), 4 << 20, &mut data) == Ok(true) {
            let _ = std::fs::write(folder.join(name), data);
        }
    }
}

/// Update the readme and licenses beside the executable, unless edited.
/// grammars/ and manifest.json stay: together they show which grammars the
/// user changed, and this version embeds its own copies.
fn refresh_documents(store: &Store, version: &str) {
    #[derive(Deserialize)]
    struct Shipped {
        files: Vec<ShippedFile>,
    }
    #[derive(Deserialize)]
    struct ShippedFile {
        path: String,
        sha256: String,
    }
    let file_hash = |path: &Path| source::hash(&mut std::fs::File::open(path).ok()?).ok();
    let shipped = std::fs::read(store.install.join("manifest.json"))
        .ok()
        .and_then(|data| serde_json::from_slice::<Shipped>(&data).ok());
    let written = store.read().documents;
    let folder = documents_folder(store, version);
    let mut updated = Vec::new();
    for name in DOCUMENTS {
        let (source, target) = (folder.join(name), store.install.join(name));
        let original = written.get(name).cloned().or_else(|| {
            let files = &shipped.as_ref()?.files;
            Some(files.iter().find(|file| file.path == name)?.sha256.clone())
        });
        if original.is_some()
            && file_hash(&target) == original
            && let Some(hash) = file_hash(&source)
            && retry(|| std::fs::rename(&source, &target)).is_ok()
        {
            updated.push((name.to_owned(), hash));
        }
    }
    let _ = std::fs::remove_dir_all(folder); // Error OK: small leftovers
    let _ = store.update(|state| state.documents.extend(updated)); // Error OK: see above
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Files {
        _folder: tempfile::TempDir,
        current: PathBuf,
        new: PathBuf,
        backup: PathBuf,
    }

    fn files() -> Files {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let (current, new, backup) = (path("vtcode"), path("new"), path("backup"));
        std::fs::write(&current, "old").unwrap();
        std::fs::write(&new, "new version").unwrap();
        Files {
            _folder: folder,
            current,
            new,
            backup,
        }
    }

    fn text(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn replacing_keeps_the_old_file_and_replaces_only_stale_backups() {
        let files = files();
        std::fs::write(&files.backup, "from an earlier update").unwrap();
        let identity = install::identity(&files.current);
        replace(&files.current, &files.new, &files.backup).unwrap();
        assert_eq!(text(&files.current), "new version");
        assert_eq!(text(&files.backup), "old");
        assert_eq!(install::identity(&files.backup), identity);
        assert!(!files.new.exists());

        // Rolling back is the same operation the other way around.
        let newer = files.current.with_file_name("newer");
        replace(&files.current, &files.backup, &newer).unwrap();
        assert_eq!(text(&files.current), "old");
        assert_eq!(text(&newer), "new version");
    }

    /// What an update of this install does is the same for another install
    /// that a newer build updates from an archive sent over SSH.
    #[test]
    fn another_install_is_updated_with_a_backup_a_trial_and_its_previous_version() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path().to_path_buf());
        store.create().unwrap();
        let current = folder.path().join("vtcode");
        std::fs::write(&current, "0.9.0").unwrap();
        std::fs::write(folder.path().join("settings.json"), "{}").unwrap();
        std::fs::write(store.staged("1.0.0"), "1.0.0").unwrap();
        store
            .update(|state| state.skipped = vec!["1.0.0".into()])
            .unwrap();

        put_in_place(&store, "1.0.0", &current, "0.9.0").unwrap();
        assert_eq!(text(&current), "1.0.0");
        assert_eq!(
            text(&install::previous_executable(folder.path(), "0.9.0")),
            "0.9.0"
        );
        assert!(!store.staged("1.0.0").exists());
        let state = store.read();
        assert_eq!(state.previous.as_deref(), Some("0.9.0"));
        assert!(state.skipped.is_empty(), "Installing it again is a choice");
        let trial: Trial =
            serde_json::from_slice(&std::fs::read(store.folder.join(TRIAL)).unwrap()).unwrap();
        assert_eq!(
            (trial.version.as_str(), trial.previous.as_str()),
            ("1.0.0", "0.9.0")
        );
        assert!(
            store
                .folder
                .join("config-before-update-from-0.9.0/settings.json")
                .is_file()
        );

        // Without the staged file, nothing changes.
        assert!(put_in_place(&store, "1.1.0", &current, "1.0.0").is_err());
        assert_eq!(text(&current), "1.0.0");
        assert_eq!(store.read().previous.as_deref(), Some("0.9.0"));
    }

    #[test]
    fn installed_versions_come_only_from_vtcode() {
        let folder = tempfile::tempdir().unwrap();
        assert!(installed_version(&folder.path().join("missing")).is_err());
        // This test binary prints test output for --version, not a version.
        let test_binary = std::env::current_exe().unwrap();
        assert!(installed_version(&test_binary).is_err());
    }

    #[test]
    fn an_interrupted_replacement_can_be_repeated() {
        let files = files();
        // Stopped after the backup was made, before the rename.
        assert!(prepare_backup(&files.current, &files.backup).unwrap());
        assert_eq!(text(&files.current), "old");
        replace(&files.current, &files.new, &files.backup).unwrap();
        assert_eq!(text(&files.current), "new version");
        assert_eq!(text(&files.backup), "old");
    }

    #[test]
    fn a_failed_replacement_leaves_the_current_version() {
        let files = files();
        std::fs::remove_file(&files.new).unwrap();
        assert!(replace(&files.current, &files.new, &files.backup).is_err());
        assert_eq!(text(&files.current), "old");
        let aside = files.current.with_file_name("aside");
        assert!(move_aside(&files.current, &files.new, &aside).is_err());
        assert_eq!(text(&files.current), "old");
        assert!(!aside.exists());

        std::fs::write(&files.new, "new version").unwrap();
        move_aside(&files.current, &files.new, &aside).unwrap();
        assert_eq!(text(&files.current), "new version");
        assert_eq!(text(&aside), "old");
    }

    #[cfg(windows)]
    #[test]
    fn a_running_executable_can_be_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let system = std::env::var_os("SystemRoot").unwrap();
        let ping = PathBuf::from(system).join("System32/PING.EXE");
        std::fs::copy(ping, path("vtcode.exe")).unwrap();
        std::fs::write(path("new.exe"), "new version").unwrap();
        let mut child = Command::new(path("vtcode.exe"))
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let result = replace(&path("vtcode.exe"), &path("new.exe"), &path("backup.exe"));
        let running = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        result.unwrap();
        assert!(running);
        assert_eq!(text(&path("vtcode.exe")), "new version");
        assert!(path("backup.exe").is_file());
    }

    #[test]
    fn the_self_test_rejects_anything_but_the_expected_build() {
        let timeout = Duration::from_secs(5);
        let folder = tempfile::tempdir().unwrap();
        let damaged = folder
            .path()
            .join(format!("damaged{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&damaged, "not a program").unwrap();
        assert!(self_test(&damaged, "1.0.0", Duration::from_millis(300)).is_err());
        assert!(self_test(&folder.path().join("missing"), "1.0.0", timeout).is_err());
        // A real program that does not know the flag.
        let test_binary = std::env::current_exe().unwrap();
        assert!(self_test(&test_binary, "1.0.0", timeout).is_err());
    }

    #[test]
    fn only_attempts_whose_process_ended_count_as_crashes() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path().into());
        store.create().unwrap();
        assert_eq!(begin_trial(&store), None);
        let trial = |version: &str| {
            let trial = Trial {
                version: version.into(),
                previous: "0.0.1".into(),
            };
            store
                .write_atomic(TRIAL, &serde_json::to_vec(&trial).unwrap())
                .unwrap();
        };
        let exists = || store.folder.join(TRIAL).exists();

        // An update that stopped before its rename leaves another version.
        trial("9999.0.0");
        assert_eq!(begin_trial(&store), None);
        assert!(!exists());

        trial(install::VERSION);
        let open = |id: u32| {
            let path = store.folder.join(format!("{ATTEMPT}{id}.lock"));
            FileLock::try_acquire(crate::fs_ops::open_lock_file(&path).unwrap()).unwrap()
        };
        let (_running, crashed) = (open(1), open(2));
        assert_eq!(crashed_attempts(&store), 0);
        drop(crashed);
        assert_eq!(crashed_attempts(&store), 1);
        // One crash is not enough to roll back, and this start is tracked.
        assert_eq!(begin_trial(&store), None);
        assert_eq!(attempts(&store).len(), 3);
        assert_eq!(crashed_attempts(&store), 1);
        let backup = install::previous_executable(folder.path(), "0.0.1");
        std::fs::write(&backup, "previous editor").unwrap();
        store
            .update(|state| state.previous = Some("0.0.1".into()))
            .unwrap();
        cancel_trial(&store);
        assert!(exists() && backup.exists());
        assert_eq!(crashed_attempts(&store), 1);

        // A late success from this window must not confirm a newer update.
        trial("9999.0.0");
        finish_trial(&store);
        assert!(exists() && backup.exists());
        assert_eq!(store.read().previous.as_deref(), Some("0.0.1"));

        trial(install::VERSION);
        assert_eq!(begin_trial(&store), None);
        finish_trial(&store);
        assert!(!exists());
        assert!(!backup.exists());
        assert_eq!(store.read().previous, None);

        // Existing installs can have a confirmed backup with no trial file.
        std::fs::write(&backup, "legacy backup").unwrap();
        store
            .update(|state| state.previous = Some("0.0.1".into()))
            .unwrap();
        finish_trial(&store);
        assert!(!backup.exists());
        assert_eq!(store.read().previous, None);
    }

    #[test]
    fn documents_update_only_while_they_are_unedited() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path().into());
        store.create().unwrap();
        let hash = |text: &str| source::hash(&mut text.as_bytes()).unwrap();
        for name in DOCUMENTS {
            std::fs::write(folder.path().join(name), "first").unwrap();
        }
        std::fs::write(folder.path().join("LICENSE"), "edited").unwrap();
        let shipped =
            DOCUMENTS.map(|name| serde_json::json!({"path": name, "sha256": hash("first")}));
        std::fs::write(
            folder.path().join("manifest.json"),
            serde_json::json!({ "files": shipped }).to_string(),
        )
        .unwrap();
        for next in ["second", "third"] {
            let staged = documents_folder(&store, next);
            std::fs::create_dir_all(&staged).unwrap();
            for name in DOCUMENTS {
                std::fs::write(staged.join(name), next).unwrap();
            }
            refresh_documents(&store, next);
            assert_eq!(text(&folder.path().join("README.md")), next);
            assert_eq!(text(&folder.path().join("LICENSE")), "edited");
            assert!(!staged.exists());
        }
    }
}
