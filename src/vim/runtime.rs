//! Locate a local Vim runtime without launching an editor or shell.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub(crate) fn root() -> Option<PathBuf> {
    static DISCOVERED: OnceLock<Option<PathBuf>> = OnceLock::new();
    std::env::var_os("VIMRUNTIME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| DISCOVERED.get_or_init(discover).clone())
}

fn runtime_in(dir: &Path) -> Option<PathBuf> {
    let has_help = |path: &Path| path.join("doc/help.txt").is_file();
    if has_help(dir) {
        return Some(dir.to_owned());
    }
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let version: u32 = name.to_str()?.strip_prefix("vim")?.parse().ok()?;
            let path = entry.path();
            has_help(&path).then_some((version, path))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

fn discover() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("VIM")
        && let Some(runtime) = runtime_in(Path::new(&dir))
    {
        return Some(runtime);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        let executable = if cfg!(windows) { "vim.exe" } else { "vim" };
        for bin in std::env::split_paths(&paths).filter(|bin| bin.join(executable).is_file()) {
            if let Some(runtime) = runtime_in(&bin).or_else(|| {
                let prefix = bin.parent()?;
                runtime_in(&prefix.join("share/vim")).or_else(|| runtime_in(prefix))
            }) {
                return Some(runtime);
            }
        }
    }
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(var) {
                let dir = PathBuf::from(dir);
                for install in ["Vim", "Git/usr/share/vim", "Programs/Git/usr/share/vim"] {
                    if let Some(runtime) = runtime_in(&dir.join(install)) {
                        return Some(runtime);
                    }
                }
            }
        }
        None
    } else {
        [
            "/usr/share/vim",
            "/usr/local/share/vim",
            "/opt/homebrew/share/vim",
        ]
        .into_iter()
        .find_map(|dir| runtime_in(Path::new(dir)))
    }
}
