//! What this process was started from. An update can replace the executable
//! while windows are open, and the OS then reports a different path (Linux:
//! "vtcode (deleted)") or the path of another build (Windows). Everything that
//! needs the install location must use the values captured at startup.
use std::{
    io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[cfg(not(feature = "update-test"))]
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(feature = "update-test")]
pub(crate) const VERSION: &str = match option_env!("VTCODE_UPDATE_TEST_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Set by scripts/local.py while it builds an archive: "release" or "preview".
const PACKAGE: Option<&str> = option_env!("VTCODE_PACKAGE");
/// The glibc baseline of a packaged Linux build.
const GLIBC: Option<&str> = option_env!("VTCODE_GLIBC_BASELINE");

pub(crate) const LINUX_PACKAGE_TARGET: &str = "x86_64-unknown-linux";

type FileIdentity = (u64, u128);

struct Launched {
    executable: PathBuf,
    identity: Option<FileIdentity>,
}

fn launched() -> &'static Launched {
    static LAUNCHED: OnceLock<Launched> = OnceLock::new();
    LAUNCHED.get_or_init(|| {
        let executable =
            without_deleted_marker(std::env::current_exe().expect("cannot locate VTCode"));
        Launched {
            identity: identity(&executable),
            executable,
        }
    })
}

/// Record the install before anything can replace it. `main` calls this first.
pub(crate) fn capture() {
    launched();
}

/// The path this process was started from. An update may since have put
/// another version there; start helpers with [`helper_executable`] instead.
pub(crate) fn executable() -> &'static Path {
    &launched().executable
}

/// An official archive, as opposed to a cargo build or a distribution package.
pub(crate) fn is_packaged() -> bool {
    PACKAGE.is_some()
}

pub(crate) fn is_release() -> bool {
    PACKAGE == Some("release")
}

/// The archive this build came from, as named in release manifests.
pub(crate) fn package_target() -> Option<String> {
    package_target_for(
        std::env::consts::OS,
        std::env::consts::ARCH,
        cfg!(target_env = "gnu"),
        GLIBC,
    )
}

fn package_target_for(os: &str, arch: &str, gnu: bool, glibc: Option<&str>) -> Option<String> {
    match (os, arch, glibc) {
        ("windows", "x86_64", _) => Some("x86_64-pc-windows-msvc".into()),
        ("linux", "x86_64", Some("2.28")) if gnu => Some(LINUX_PACKAGE_TARGET.into()),
        _ => None,
    }
}

/// Where an update keeps the executable of `version`. It stays in the install
/// folder, so a process started from it finds the same settings and sessions.
pub(crate) fn previous_executable(folder: &Path, version: &str) -> PathBuf {
    folder.join(format!(
        ".vtcode-previous-{version}{}",
        std::env::consts::EXE_SUFFIX
    ))
}

/// This process's own build, for detached windows and console hosts. Those
/// speak a private protocol that another version may have changed.
pub(crate) fn helper_executable() -> PathBuf {
    let launched = launched();
    helper_for(&launched.executable, launched.identity, VERSION)
}

fn helper_for(executable: &Path, started: Option<FileIdentity>, version: &str) -> PathBuf {
    if started.is_none() || identity(executable) == started {
        return executable.to_path_buf();
    }
    // The executable was replaced. Some network filesystems also renumber
    // files, so without a backup the original path is still the best choice.
    executable
        .parent()
        .map(|folder| previous_executable(folder, version))
        .filter(|previous| previous.is_file())
        .unwrap_or_else(|| executable.to_path_buf())
}

pub(crate) fn identity(path: &Path) -> Option<FileIdentity> {
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    vtcode::file_source::file_identity(&file, &metadata)
}

/// Another process put a different file at this process's path. False when
/// the filesystem has no stable file numbers.
pub(crate) fn was_replaced() -> bool {
    let launched = launched();
    launched.identity.is_some() && identity(&launched.executable) != launched.identity
}

/// Linux appends this when the file was replaced before `capture` ran.
fn without_deleted_marker(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        if let Some(original) = path.as_os_str().as_bytes().strip_suffix(b" (deleted)")
            && !path.exists()
        {
            return PathBuf::from(std::ffi::OsString::from_vec(original.to_vec()));
        }
    }
    path
}

/// Reject links: replacing one would leave the real executable unchanged.
pub(crate) fn require_regular_executable() -> io::Result<()> {
    require_regular(executable())
}

pub(crate) fn require_regular(executable: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(executable)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(io::Error::other(
            "VTCode was started through a link. Update the folder the link points to.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_keep_using_this_build_after_the_executable_is_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let executable = folder.path().join("vtcode");
        std::fs::write(&executable, "old").unwrap();
        let started = identity(&executable);
        assert!(started.is_some());
        assert_eq!(helper_for(&executable, started, "1.0.0"), executable);

        let previous = previous_executable(folder.path(), "1.0.0");
        std::fs::hard_link(&executable, &previous).unwrap();
        let staged = folder.path().join("staged");
        std::fs::write(&staged, "new").unwrap();
        std::fs::rename(&staged, &executable).unwrap();
        assert_eq!(helper_for(&executable, started, "1.0.0"), previous);
        assert_eq!(std::fs::read_to_string(previous).unwrap(), "old");
        // Without its backup or a file identity, keep the original path.
        assert_eq!(helper_for(&executable, started, "0.9.0"), executable);
        assert_eq!(helper_for(&executable, None, "1.0.0"), executable);
    }

    #[test]
    fn package_targets_match_the_release_archive_names() {
        let target = |os, arch, gnu, glibc| package_target_for(os, arch, gnu, glibc);
        assert_eq!(
            target("windows", "x86_64", false, None).as_deref(),
            Some("x86_64-pc-windows-msvc")
        );
        assert_eq!(
            target("linux", "x86_64", true, Some("2.28")).as_deref(),
            Some("x86_64-unknown-linux")
        );
        // Never guess a glibc baseline, C library or processor.
        assert_eq!(target("linux", "x86_64", true, None), None);
        assert_eq!(target("linux", "x86_64", false, Some("2.28")), None);
        assert_eq!(target("linux", "aarch64", true, Some("2.28")), None);
        assert_eq!(target("windows", "aarch64", false, None), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_replaced_executable_keeps_its_original_path() {
        assert_eq!(
            without_deleted_marker("/no/such/vtcode (deleted)".into()),
            Path::new("/no/such/vtcode")
        );
    }
}
