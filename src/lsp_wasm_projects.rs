//! Folder boundaries and opt-in source lists for Wasm language servers.
//! All discovery and file reads run on the language worker.
use super::*;
use std::io::Read;
use std::path::Component;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Folder(PathBuf),
    List(PathBuf),
}

impl Choice {
    pub fn path(&self) -> &Path {
        match self {
            Self::Folder(p) | Self::List(p) => p,
        }
    }
}

#[derive(Debug)]
pub(crate) struct ScopeInfo {
    pub active: Choice,
    pub options: Vec<Choice>,
    pub file: Option<PathBuf>,
    pub count: usize,
    pub skipped: usize,
    pub limited: bool,
    pub relocated: bool,
    pub warning: Option<&'static str>,
    pub members: Arc<HashSet<String>>,
}

impl ScopeInfo {
    pub fn contains(&self, path: &Path) -> bool {
        match &self.active {
            Choice::Folder(dir) => path.starts_with(dir),
            Choice::List(_) => {
                Url::from_file_path(path).is_ok_and(|uri| self.members.contains(uri.as_str()))
            }
        }
    }
}

pub(crate) struct Project {
    pub choice: Choice,
    pub paths: Vec<PathBuf>,
    pub members: Arc<HashSet<String>>,
    pub skipped: usize,
    pub relocated: bool,
    pub limited: bool,
}

impl Project {
    pub fn folder(dir: &Path) -> Self {
        Self {
            choice: Choice::Folder(dir.to_owned()),
            paths: Vec::new(),
            members: Arc::default(),
            skipped: 0,
            relocated: false,
            limited: false,
        }
    }

    pub fn includes(&self, uri: &str) -> bool {
        match &self.choice {
            Choice::Folder(dir) => Url::parse(uri)
                .ok()
                .and_then(|u| u.to_file_path().ok())
                .is_some_and(|p| p.starts_with(dir)),
            Choice::List(_) => self.members.contains(uri),
        }
    }
}

// Discover names only. A list is read only after the user selects it.
pub(crate) fn choices(root: &Path, file: &Path, patterns: &[String]) -> Vec<Choice> {
    let mut options = Vec::new();
    if !allowed_path(root, file) {
        return options;
    }
    for dir in file.ancestors().skip(1).take_while(|d| d.starts_with(root)) {
        options.push(Choice::Folder(dir.to_owned()));
        if !patterns.is_empty()
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            let mut lists = entries
                .take(4096)
                .flatten()
                .filter(|e| {
                    !e.file_name().to_string_lossy().starts_with('.')
                        && matches_file_patterns(patterns, &e.path())
                        && e.file_type().is_ok_and(|t| t.is_file())
                })
                .map(|e| e.path())
                .take(32)
                .collect::<Vec<_>>();
            lists.sort();
            options.extend(lists.into_iter().map(Choice::List));
        }
    }
    options
}

// WalkDir normally enforces this policy. Listed paths and a focused
// subdirectory can bypass the walk, so check their ancestors too.
pub(crate) fn allowed_path(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let remote = crate::remote::workspace::is_view_key(root);
    if remote && !crate::remote::workspace::is_workspace_key(root, path) {
        return false;
    }
    let mut current = root.to_path_buf();
    for (depth, part) in relative.components().enumerate() {
        let Component::Normal(name) = part else {
            return false;
        };
        let name = name.to_string_lossy();
        if depth >= 32
            || name.starts_with('.')
            || matches!(
                name.as_ref(),
                "target" | "node_modules" | "__pycache__" | "venv" | "dist" | "build"
            )
        {
            return false;
        }
        current.push(part);
        // A remote view key is opaque to the UI. The host checks the same
        // exclusions and every symlink on its native path before any read.
        if !remote && current.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return false;
        }
    }
    true
}

pub(crate) fn scan_folder(
    root: &Path,
    folder: &Path,
    patterns: &[String],
    cancel: &crate::background::CancellationToken,
) -> Option<Project> {
    if !allowed_path(root, folder) || !folder.is_dir() {
        return None;
    }
    let mut project = Project::folder(folder);
    let depth = folder.strip_prefix(root).ok()?.components().count();
    for (i, entry) in walkdir::WalkDir::new(folder)
        .follow_links(false)
        .max_depth(32 - depth)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !crate::extension_wasm::should_skip_workspace_entry(e))
        .flatten()
        .enumerate()
    {
        if cancel.is_cancelled() {
            return None;
        }
        if i == 100_000 || project.paths.len() == MAX_FILES {
            project.limited = true;
            break;
        }
        if entry.file_type().is_file() && matches_file_patterns(patterns, entry.path()) {
            project.paths.push(entry.into_path());
        }
    }
    Some(project)
}

pub(crate) fn read_source(
    root: &Path,
    path: &Path,
    patterns: &[String],
    budget: usize,
) -> Option<String> {
    if !root.is_absolute()
        || !allowed_path(root, path)
        || !matches_file_patterns(patterns, path)
        || !path.symlink_metadata().ok()?.is_file()
        || !path
            .canonicalize()
            .ok()?
            .starts_with(root.canonicalize().ok()?)
    {
        return None;
    }
    let max = MAX_SOURCE.min(budget);
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max as u64 {
        return None;
    }
    let mut source = String::with_capacity(len as usize);
    file.take(max as u64 + 1).read_to_string(&mut source).ok()?;
    (source.len() <= max && !source.contains('\0')).then_some(source)
}

fn resolve(root: &Path, dir: &Path, path: &Path) -> Option<PathBuf> {
    let mut out = dir.to_path_buf();
    let relative = if path.is_absolute() {
        out = root.to_path_buf();
        // A Windows headless root is canonical (verbatim), while generated
        // lists usually use ordinary drive paths.
        crate::native_paths::strip_spelling_prefix(path, root)?
    } else {
        path
    };
    for part in relative.components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::CurDir => (),
            Component::ParentDir if out != root => {
                out.pop();
            }
            _ => return None,
        }
    }
    Some(out)
}

impl Project {
    pub fn read(
        root: &Path,
        file: Option<&Path>,
        list: &Path,
        patterns: &[String],
        independent: bool,
    ) -> Option<Self> {
        if !allowed_path(root, list) || !list.symlink_metadata().ok()?.is_file() {
            return None;
        }
        const LIMIT: u64 = 1 << 20;
        let dir = list.parent()?;
        let mut text = String::new();
        std::fs::File::open(list)
            .ok()?
            .take(LIMIT + 1)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() > LIMIT as usize || text.contains('\0') {
            return None;
        }
        let entries: Vec<_> = text
            .trim_start_matches('\u{feff}')
            .lines()
            .map(|s| s.trim().trim_matches('"'))
            .filter(|s| !s.is_empty() && !s.starts_with(['#', '+', '-']) && !s.starts_with("//"))
            .map(Path::new)
            .filter(|p| matches_file_patterns(patterns, p))
            .take(MAX_FILES + 1)
            .collect();

        // A copied project can still contain absolute paths from its original
        // checkout. Anchor them on the active file including the design folder.
        // Never follow the original paths outside this workspace.
        let relocated = (|| {
            let Some(file) = file else {
                // Generated layouts can repeat a name (core/rtl/core).
                // Every source must agree on its nearest matching ancestor.
                // The resolved list still needs a readable local member.
                let name = dir.file_name()?;
                let mut origin = None;
                for path in &entries {
                    if !path.is_absolute()
                        || crate::native_paths::strip_spelling_prefix(path, root).is_some()
                    {
                        return None;
                    }
                    let candidate = path
                        .ancestors()
                        .skip(1)
                        .find(|p| p.file_name() == Some(name))?;
                    if origin.is_some_and(|p| p != candidate) {
                        return None;
                    }
                    origin = Some(candidate);
                }
                return Some((origin?, dir));
            };
            if entries
                .iter()
                .any(|p| resolve(root, dir, p).as_deref() == Some(file))
            {
                return None;
            }
            let parent = dir.parent()?;
            let suffix = file.strip_prefix(parent).ok()?;
            let mut candidates = entries
                .iter()
                .filter(|p| p.is_absolute() && !p.starts_with(root) && p.ends_with(suffix));
            let original = candidates
                .next()?
                .ancestors()
                .nth(suffix.components().count())?;
            candidates.next().is_none().then_some((original, parent))
        })();
        let mut members = HashSet::new();
        let mut paths = Vec::new();
        let limited = entries.len() > MAX_FILES;
        let mut skipped = 0;
        for entry in entries.into_iter().take(MAX_FILES) {
            let path = match relocated {
                Some((original, parent)) if entry.is_absolute() => entry
                    .strip_prefix(original)
                    .ok()
                    .map(|suffix| parent.join(suffix)),
                _ => resolve(root, dir, entry),
            };
            if let Some(path) = path
                && path.starts_with(root)
                && !path.components().any(|p| p == Component::ParentDir)
                && let Ok(uri) = Url::from_file_path(&path)
            {
                if members.insert(uri.to_string()) {
                    paths.push(path);
                }
            } else {
                skipped += 1;
            }
        }
        // Only a deliberate pick in the browser may exclude the active file.
        // Never allow an empty list to fall through to a full workspace scan.
        if !file
            .is_some_and(|p| Url::from_file_path(p).is_ok_and(|uri| members.contains(uri.as_str())))
            && (!independent || !paths.iter().any(|p| allowed_path(root, p) && p.is_file()))
        {
            return None;
        }
        Some(Self {
            choice: Choice::List(list.to_owned()),
            paths,
            members: Arc::new(members),
            skipped,
            relocated: relocated.is_some(),
            limited,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn find(root: &Path, file: &Path) -> Option<Project> {
        Project::read(
            root,
            Some(file),
            &root.join("design/FILELIST.f"),
            &["*.sv".into(), "*.vhd".into()],
            false,
        )
    }

    #[test]
    fn explicit_list_owns_only_member_files_and_preserves_shared_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("design");
        fs::create_dir_all(dir.join("control")).unwrap();
        fs::write(root.join("FILELIST.f"), "design/top.sv\nother.sv\n").unwrap();
        fs::write(dir.join("FILELIST.f"),
            "\u{feff}./top.sv\r\ncontrol/Decoder.sv\n../shared.vhd\ncontrol/Decoder.sv\n../../outside.sv\nignore.txt\n# comment.sv\n").unwrap();
        let project = find(root, &dir.join("top.sv")).unwrap();
        assert_eq!(
            project.paths,
            [
                dir.join("top.sv"),
                dir.join("control/Decoder.sv"),
                root.join("shared.vhd")
            ]
        );
        assert_eq!(
            find(root, &dir.join("control/Decoder.sv")).unwrap().choice,
            project.choice
        );
        assert!(find(root, &dir.join("unlisted.sv")).is_none());
        assert!(!allowed_path(root, &dir.join("target/bad.sv")));
        assert!(!allowed_path(root, &dir.join(".hidden/bad.sv")));
        assert!(!allowed_path(root, &root.join("../outside.sv")));
    }

    #[test]
    fn relocated_lists_are_anchored_on_the_design_and_do_not_read_the_original() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("copy");
        let dir = root.join("core");
        let old = tmp.path().join("original");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("FILELIST.f"),
            format!(
                "{}\n{}\n{}\n",
                old.join("core/top.sv").display(),
                old.join("core/fu/add.sv").display(),
                tmp.path().join("unrelated/add.sv").display()
            ),
        )
        .unwrap();
        let project = Project::read(
            &root,
            Some(&dir.join("top.sv")),
            &dir.join("FILELIST.f"),
            &["*.sv".into()],
            false,
        )
        .unwrap();
        assert!(project.relocated);
        assert_eq!(project.paths, [dir.join("top.sv"), dir.join("fu/add.sv")]);
    }

    #[test]
    fn no_editor_rebases_copied_cps_lists_only_under_one_design() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("copy");
        let dir = root.join("core");
        let old = tmp.path().join("original/core/rtl/core");
        let list = dir.join("FILELIST.f");
        fs::create_dir_all(dir.join("units")).unwrap();
        fs::write(dir.join("top.sv"), "module top; endmodule").unwrap();
        fs::write(dir.join("units/alu.sv"), "module alu; endmodule").unwrap();
        let paths = |other: &Path| {
            format!(
                "{}\n{}\n",
                old.join("top.sv").display(),
                other.join("units/alu.sv").display()
            )
        };
        fs::write(&list, paths(&old)).unwrap();
        let project = Project::read(&root, None, &list, &["*.sv".into()], true).unwrap();
        assert!(project.relocated);
        assert_eq!(
            project.paths,
            [dir.join("top.sv"), dir.join("units/alu.sv")]
        );
        fs::write(&list, paths(&tmp.path().join("other/core"))).unwrap();
        assert!(Project::read(&root, None, &list, &["*.sv".into()], true).is_none());
    }

    #[test]
    fn manual_lists_can_select_another_design_without_relocating_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let active = root.join("core/top.sv");
        let other = root.join("copy/core/top.sv");
        fs::create_dir_all(active.parent().unwrap()).unwrap();
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, "module other; endmodule").unwrap();
        let list = root.join("core/other.f");
        fs::write(&list, other.display().to_string()).unwrap();
        let patterns = ["*.sv".into()];
        assert!(Project::read(root, Some(&active), &list, &patterns, false).is_none());
        let design = Project::read(root, Some(&active), &list, &patterns, true).unwrap();
        assert_eq!(design.paths, [other]);
        assert!(!design.relocated);
        fs::write(&list, "missing.sv").unwrap();
        assert!(Project::read(root, Some(&active), &list, &patterns, true).is_none());
    }

    #[test]
    fn folders_are_the_default_even_next_to_a_list() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join("core");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("wrong.f"), "missing.sv").unwrap();
        let top = dir.join("top.sv");
        let choices = choices(root, &top, &["*.f".into()]);
        assert_eq!(
            choices,
            [
                Choice::Folder(dir.clone()),
                Choice::List(dir.join("wrong.f")),
                Choice::Folder(root.to_owned())
            ]
        );
        let project = Project::folder(&dir);
        assert!(project.includes(Url::from_file_path(dir.join("fu/add.sv")).unwrap().as_str()));
        assert!(
            !project.includes(
                Url::from_file_path(root.join("core_copy/add.sv"))
                    .unwrap()
                    .as_str()
            )
        );
        assert!(
            Project::read(
                root,
                Some(&top),
                &dir.join("wrong.f"),
                &["*.sv".into()],
                false
            )
            .is_none()
        );
    }
}
