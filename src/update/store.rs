//! Update files and locks, shared by every window started from this install.
//! Windows and Linux builds can share one portable folder, so each has its
//! own subfolder.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
use vtcode::file_source::FileLock;

const MAX_STATE_BYTES: u64 = 4 * 1024 * 1024;
const STATE_WAIT: Duration = Duration::from_secs(5);

/// Every field is optional, so older and newer versions can share this file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct State {
    /// Unix seconds of the last finished check.
    pub checked: u64,
    /// The signed bytes of the latest release. Verify them after every read.
    pub release: Option<String>,
    /// The newest signed version seen. Older ones may be replayed.
    pub newest: Option<String>,
    /// A downloaded and tested version, ready to be put in place.
    pub ready: Option<String>,
    /// The signed bytes that describe `ready`. A newer release can replace
    /// `release` while the prepared one waits.
    pub ready_release: Option<String>,
    /// The version whose notice was shown. The status bar keeps its item.
    pub announced: Option<String>,
    /// Versions that were rolled back.
    pub skipped: Vec<String>,
    /// The version that `--rollback` and crash recovery return to.
    pub previous: Option<String>,
    /// Set by a rollback, shown once by the next window.
    pub message: Option<String>,
    /// SHA-256 of the docs written by updates, to notice edits.
    pub documents: BTreeMap<String, String>,
}

#[derive(Clone)]
pub(crate) struct Store {
    /// The folder that holds the executable and the user's data.
    pub install: PathBuf,
    /// `.vtcode/updates/<os>`
    pub folder: PathBuf,
}

impl Store {
    pub(crate) fn current() -> Self {
        Self::new(crate::portable::base_dir())
    }

    pub(crate) fn new(install: PathBuf) -> Self {
        let folder = install.join(".vtcode/updates").join(std::env::consts::OS);
        Self { install, folder }
    }

    pub(crate) fn read(&self) -> State {
        let mut data = Vec::new();
        let read = std::fs::File::open(self.folder.join("state.json"))
            .and_then(|file| file.take(MAX_STATE_BYTES + 1).read_to_end(&mut data));
        if read.is_err() || data.len() as u64 > MAX_STATE_BYTES {
            return State::default();
        }
        // This only holds what another check would find again.
        serde_json::from_slice(&data).unwrap_or_default()
    }

    pub(crate) fn update(&self, edit: impl FnOnce(&mut State)) -> io::Result<State> {
        self.create()?;
        let lock = crate::fs_ops::open_lock_file(&self.folder.join("state.lock"))?;
        let _lock = FileLock::try_acquire_before(lock, Instant::now() + STATE_WAIT)
            .map_err(|_| io::Error::other("The update state is busy"))?;
        let mut state = self.read();
        let before = state.clone();
        edit(&mut state);
        if state != before {
            self.write_atomic("state.json", &serde_json::to_vec_pretty(&state)?)?;
        }
        Ok(state)
    }

    pub(crate) fn write_atomic(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let mut temporary = tempfile::NamedTempFile::new_in(&self.folder)?;
        temporary.write_all(data)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.folder.join(name))
            .map(drop)
            .map_err(|error| error.error)
    }

    pub(crate) fn create(&self) -> io::Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        if !self.folder.exists() {
            std::fs::create_dir_all(self.install.join(".vtcode"))?;
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        }
        builder.create(&self.folder)
    }

    /// Held while downloading, replacing the executable or cleaning up.
    pub(crate) fn lock(&self, wait: Duration) -> Result<FileLock, String> {
        self.create()
            .map_err(|error| format!("Cannot write to {}: {error}", self.folder.display()))?;
        let file = crate::fs_ops::open_lock_file(&self.folder.join("update.lock"))
            .map_err(|error| format!("Cannot open the update lock: {error}"))?;
        FileLock::try_acquire_before(file, Instant::now() + wait).map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => "Another VTCode window is already updating".into(),
            std::fs::TryLockError::Error(error) => format!("Cannot lock updates: {error}"),
        })
    }

    pub(crate) fn download(&self, archive: &str) -> PathBuf {
        self.folder.join(format!("{archive}.part"))
    }

    /// The new executable waits in the install folder. The final rename then
    /// stays on one filesystem and the file gets the folder's permissions.
    pub(crate) fn staged(&self, version: &str) -> PathBuf {
        self.install.join(format!(
            ".vtcode-update-{version}{}",
            std::env::consts::EXE_SUFFIX
        ))
    }

    fn running(&self, version: &str) -> PathBuf {
        self.folder.join(format!("running-{version}.lock"))
    }

    /// Tell other processes that `version` is in use. The OS releases the
    /// lock even after a crash, unlike a list of process IDs.
    pub(crate) fn hold(&self, version: &str) -> io::Result<()> {
        self.create()?;
        let file = crate::fs_ops::open_lock_file(&self.running(version))?;
        let lock = FileLock::acquire_shared(file)?;
        *held() = Some(lock);
        Ok(())
    }

    pub(crate) fn release_hold(&self) {
        held().take();
    }

    /// Exclusive access to every version, or `None` while another process
    /// from this install is running. Release this process's hold first.
    pub(crate) fn no_other_process(&self) -> Option<Vec<FileLock>> {
        let mut locks = Vec::new();
        for entry in std::fs::read_dir(&self.folder).ok()? {
            let name = entry.ok()?.file_name();
            let name = name.to_str()?;
            if let Some(version) = name
                .strip_prefix("running-")
                .and_then(|name| name.strip_suffix(".lock"))
            {
                locks.push(self.try_exclusive(version)?);
            }
        }
        Some(locks)
    }

    fn try_exclusive(&self, version: &str) -> Option<FileLock> {
        let file = crate::fs_ops::open_lock_file(&self.running(version)).ok()?;
        FileLock::try_acquire(file).ok()
    }

    /// Remove what earlier updates left behind. Call with [`Store::lock`].
    /// A backup that some process still runs from stays, because that
    /// process needs it to start its helpers.
    pub(crate) fn clean_up(&self) {
        // Locks on network drives may not reach other machines, and removing
        // an executable there can crash the machines that are running it.
        if super::apply::is_network(&self.install) {
            return;
        }
        let state = self.read();
        let keep_ready = state.ready.as_deref().map(|version| self.staged(version));
        for path in files(&self.install) {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let name = name
                .strip_suffix(std::env::consts::EXE_SUFFIX)
                .unwrap_or(name);
            if let Some(version) = name.strip_prefix(".vtcode-previous-") {
                // Names for another OS do not match this OS's path exactly.
                let own = path == crate::install::previous_executable(&self.install, version);
                if own
                    && semver::Version::parse(version).is_ok()
                    && state.previous.as_deref() != Some(version)
                    && let Some(_unused) = self.try_exclusive(version)
                {
                    let _ = std::fs::remove_file(&path); // Error OK: retried next time
                }
            } else if let Some(version) = name.strip_prefix(".vtcode-update-")
                && path == self.staged(version)
                && semver::Version::parse(version).is_ok()
                && keep_ready.as_ref() != Some(&path)
            {
                let _ = std::fs::remove_file(&path); // Error OK: retried next time
            }
        }
        for entry in std::fs::read_dir(&self.folder)
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Some(version) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("documents-"))
                && state.ready.as_deref() != Some(version)
            {
                let _ = std::fs::remove_dir_all(entry.path()); // Error OK: retried next time
            }
        }
        for path in files(&self.folder) {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let days = match name {
                name if name.starts_with("restart-") && name.ends_with(".json") => 1,
                name if name.ends_with(".part") => 14,
                _ => continue,
            };
            let old = path
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                .is_some_and(|age| age > Duration::from_secs(days * 24 * 60 * 60));
            if old {
                let _ = std::fs::remove_file(&path); // Error OK: retried next time
            }
        }
    }
}

fn held() -> std::sync::MutexGuard<'static, Option<FileLock>> {
    static HELD: Mutex<Option<FileLock>> = Mutex::new(None);
    HELD.lock().unwrap_or_else(|error| error.into_inner())
}

fn files(folder: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_survives_damage_unknown_fields_and_concurrent_edits() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path().into());
        assert_eq!(store.read(), State::default());
        std::thread::scope(|scope| {
            for index in 0..8 {
                let store = store.clone();
                scope.spawn(move || {
                    store
                        .update(|state| state.skipped.push(index.to_string()))
                        .unwrap();
                });
            }
        });
        assert_eq!(store.read().skipped.len(), 8);
        std::fs::write(
            store.folder.join("state.json"),
            r#"{"checked": 5, "future": true}"#,
        )
        .unwrap();
        assert_eq!(store.read().checked, 5);
        std::fs::write(store.folder.join("state.json"), "damaged").unwrap();
        assert_eq!(store.read(), State::default());
    }

    #[test]
    fn clean_up_keeps_the_rollback_version_running_versions_and_other_files() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::new(folder.path().into());
        store
            .update(|state| {
                state.previous = Some("2.0.0".into());
                state.ready = Some("4.0.0".into());
            })
            .unwrap();
        let previous = |version: &str| crate::install::previous_executable(folder.path(), version);
        let kept = [
            previous("2.0.0"),
            previous("3.0.0"),
            store.staged("4.0.0"),
            folder.path().join(".vtcode-previous-notes"),
            folder.path().join("settings.json"),
        ];
        let removed = [previous("1.0.0"), store.staged("3.5.0")];
        for path in kept.iter().chain(&removed) {
            std::fs::write(path, "x").unwrap();
        }
        // Another process still runs 3.0.0.
        let file = crate::fs_ops::open_lock_file(&store.running("3.0.0")).unwrap();
        let running = FileLock::acquire_shared(file).unwrap();
        assert!(store.no_other_process().is_none());
        store.clean_up();
        for path in &kept {
            assert!(path.exists(), "{}", path.display());
        }
        for path in &removed {
            assert!(!path.exists(), "{}", path.display());
        }
        drop(running);
        assert!(store.no_other_process().is_some());
        store.clean_up();
        assert!(!previous("3.0.0").exists());
        assert!(previous("2.0.0").exists());
    }
}
