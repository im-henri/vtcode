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
            Choice::Folder(dir) => walk_includes(dir, path),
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
                .is_some_and(|p| walk_includes(dir, &p)),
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

/// An explicit choice (a picked folder or list, or a list entry) may sit in a
/// hidden or generated folder: `.bender` checkouts and `build/` outputs are
/// common RTL sources. Folder walks skip those separately, see [`walk_includes`].
/// A link is followed only when its target stays inside the workspace.
pub(crate) fn allowed_path(root: &Path, path: &Path) -> bool {
    source_path_problem(root, path).is_none()
}

/// Folders found free of links that leave the workspace while one pass of
/// sources is read, and the workspace's canonical path. Thousands of sources
/// share a few hundred folders: each folder is checked once per pass. The file
/// itself is checked on every read.
#[derive(Default)]
pub(crate) struct SourceChecks {
    root: PathBuf,
    canonical_root: Option<Option<PathBuf>>,
    folders: HashSet<PathBuf>,
}

impl SourceChecks {
    /// Forget what was checked: links may have changed since.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// What was checked holds for one workspace root only.
    fn use_root(&mut self, root: &Path) {
        if self.root != root {
            *self = Self {
                root: root.to_owned(),
                ..Self::default()
            };
        }
    }

    fn canonical_root(&mut self) -> Option<&PathBuf> {
        let root = &self.root;
        self.canonical_root
            .get_or_insert_with(|| root.canonicalize().ok())
            .as_ref()
    }
}

/// Why `path` cannot be a source of the workspace at `root`, for the picker.
pub(crate) fn source_path_problem(root: &Path, path: &Path) -> Option<String> {
    source_path_problem_with(root, path, &mut SourceChecks::default())
}

fn source_path_problem_with(root: &Path, path: &Path, checks: &mut SourceChecks) -> Option<String> {
    let Ok(relative) = path.strip_prefix(root) else {
        return Some("Choose a path inside the current workspace.".into());
    };
    let remote = crate::remote::workspace::is_view_key(root);
    if remote && !crate::remote::workspace::is_workspace_key(root, path) {
        return Some("Choose a path inside the remote workspace.".into());
    }
    checks.use_root(root);
    let mut current = root.to_path_buf();
    let count = relative.components().count();
    for (depth, part) in relative.components().enumerate() {
        let Component::Normal(name) = part else {
            return Some("Source paths cannot contain “..”.".into());
        };
        if depth >= 32 {
            return Some("Sources can be at most 32 folders deep in the workspace.".into());
        }
        current.push(name);
        let folder = depth + 1 < count;
        if folder && checks.folders.contains(&current) {
            continue;
        }
        // A remote view key is opaque to the UI. The host checks every link on
        // its native path before any read.
        if !remote && current.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            let inside = checks
                .canonical_root()
                .cloned()
                .is_some_and(|root| current.canonicalize().is_ok_and(|t| t.starts_with(root)));
            if !inside {
                return Some(format!(
                    "“{}” is a link to a location outside the workspace.",
                    name.to_string_lossy()
                ));
            }
        }
        if folder {
            checks.folders.insert(current.clone());
        }
    }
    None
}

/// Map another spelling of a local workspace path (letter case on Windows, a
/// linked parent folder) onto the workspace's own spelling.
pub(crate) fn workspace_spelling(root: &Path, path: &Path) -> Option<PathBuf> {
    if path.starts_with(root) {
        return Some(path.to_owned());
    }
    let relative = root_relative(root, &CanonicalRoot::new(), path)?;
    Some(root.join(relative))
}

/// Dotfiles are never sources, even when a list names one.
pub(crate) fn source_name_allowed(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| !name.to_string_lossy().starts_with('.'))
}

/// Match the folder walk below a chosen folder, which skips hidden entries and
/// generated folders. The chosen folder itself may be either.
pub(crate) fn walk_includes(dir: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(dir) else {
        return false;
    };
    let count = relative.components().count();
    relative.components().enumerate().all(|(index, part)| {
        let name = part.as_os_str().to_string_lossy();
        !name.starts_with('.')
            && (index + 1 == count || !crate::extension_wasm::skipped_workspace_dir(&name))
    })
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
    read_source_with(root, path, patterns, budget, &mut SourceChecks::default())
}

/// `read_source` for one of many files, reusing the folder checks of the
/// others.
pub(crate) fn read_source_with(
    root: &Path,
    path: &Path,
    patterns: &[String],
    budget: usize,
    checks: &mut SourceChecks,
) -> Option<String> {
    if !root.is_absolute()
        || source_path_problem_with(root, path, checks).is_some()
        || !source_name_allowed(path)
        || !matches_file_patterns(patterns, path)
        || !path.is_file()
        || !path
            .canonicalize()
            .ok()?
            .starts_with(checks.canonical_root()?)
    {
        return None;
    }
    let max = MAX_SOURCE.min(budget);
    let file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(max as u64 + 1).read_to_end(&mut bytes).ok()?;
    if memchr::memchr(0, &bytes).is_some() {
        return None;
    }
    // Older sources spell comments in a national encoding. One character per
    // byte keeps their columns.
    let source = String::from_utf8(bytes).unwrap_or_else(|e| {
        encoding_rs::WINDOWS_1252
            .decode(e.as_bytes())
            .0
            .into_owned()
    });
    (source.len() <= max).then_some(source)
}

/// Where `path`, written relative to `dir`, lies in the workspace.
pub(crate) fn inside_workspace(root: &Path, dir: &Path, path: &Path) -> Option<PathBuf> {
    resolve(root, &CanonicalRoot::new(), dir, path)
}

type CanonicalRoot = std::cell::OnceCell<Option<PathBuf>>;

/// The part of an absolute `path` below `root`. A Windows headless root is
/// canonical (verbatim), while generated lists usually use ordinary drive
/// paths. Lists also often spell the workspace through a link (an automounted
/// home, a linked checkout) while a remote host's root is canonical, so compare
/// resolved spellings when the plain ones differ.
fn root_relative<'a>(
    root: &Path,
    canonical: &CanonicalRoot,
    path: &'a Path,
) -> Option<std::borrow::Cow<'a, Path>> {
    if let Some(relative) = crate::native_paths::strip_spelling_prefix(path, root) {
        return Some(relative.into());
    }
    let canonical = canonical
        .get_or_init(|| root.canonicalize().ok())
        .as_ref()?;
    // A listed file may be missing: resolve its deepest existing ancestor.
    let mut existing = path;
    let mut missing = Vec::new();
    let resolved = loop {
        if let Ok(resolved) = existing.canonicalize() {
            break resolved;
        }
        missing.push(existing.file_name()?);
        existing = existing.parent()?;
    };
    let mut relative = resolved.strip_prefix(canonical).ok()?.to_path_buf();
    relative.extend(missing.into_iter().rev());
    Some(relative.into())
}

fn resolve(root: &Path, canonical: &CanonicalRoot, dir: &Path, path: &Path) -> Option<PathBuf> {
    let mut out = dir.to_path_buf();
    let relative = if path.is_absolute() {
        out = root.to_path_buf();
        root_relative(root, canonical, path)?
    } else {
        path.into()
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
        if !allowed_path(root, list) || !list.is_file() {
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

        let canonical = CanonicalRoot::new();
        let inside = |path: &Path| root_relative(root, &canonical, path).is_some();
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
                    if !path.is_absolute() || inside(path) {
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
                .any(|p| resolve(root, &canonical, dir, p).as_deref() == Some(file))
            {
                return None;
            }
            let parent = dir.parent()?;
            let suffix = file.strip_prefix(parent).ok()?;
            let mut candidates = entries
                .iter()
                .filter(|p| p.is_absolute() && !inside(p) && p.ends_with(suffix));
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
                _ => resolve(root, &canonical, dir, entry),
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
        assert!(!allowed_path(root, &root.join("../outside.sv")));
    }

    #[test]
    fn explicit_choices_may_name_generated_or_hidden_folders_that_walks_skip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in ["build/gen", ".bender/git/dep", "rtl/build", "rtl/.cache"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "build/gen/top.sv",
            ".bender/git/dep/fifo.sv",
            "rtl/build/out.sv",
            "rtl/.cache/x.sv",
            "rtl/core.sv",
            "rtl/.hidden.sv",
        ] {
            fs::write(root.join(file), "module m; endmodule").unwrap();
        }
        let patterns = ["*.sv".to_string()];
        for path in ["build", "build/gen/top.sv", ".bender/git/dep/fifo.sv"] {
            assert_eq!(source_path_problem(root, &root.join(path)), None, "{path}");
        }
        assert!(source_path_problem(root, &root.join("../x")).is_some());
        assert!(
            source_path_problem(root, &root.parent().unwrap().join("x"))
                .unwrap()
                .contains("inside the current workspace")
        );
        let cancel = crate::background::CancellationToken::new();
        let scan = |dir: &str| {
            let mut paths = scan_folder(root, &root.join(dir), &patterns, &cancel)
                .unwrap()
                .paths;
            paths.sort();
            paths
        };
        assert_eq!(scan("build"), [root.join("build/gen/top.sv")]);
        assert_eq!(scan("rtl"), [root.join("rtl/core.sv")]);
        let chosen = Project::folder(&root.join("rtl"));
        let uri = |path: &str| Url::from_file_path(root.join(path)).unwrap().to_string();
        assert!(chosen.includes(&uri("rtl/core.sv")));
        assert!(!chosen.includes(&uri("rtl/build/out.sv")));
        assert!(!chosen.includes(&uri("rtl/.cache/x.sv")));
        assert!(Project::folder(&root.join("build")).includes(&uri("build/gen/top.sv")));
        assert!(read_source(root, &root.join(".bender/git/dep/fifo.sv"), &patterns, 99).is_some());
        assert!(read_source(root, &root.join("rtl/.hidden.sv"), &patterns, 99).is_none());

        let list = root.join("rtl/gen.f");
        fs::write(
            &list,
            "../build/gen/top.sv\n../.bender/git/dep/fifo.sv\n.hidden.sv\n",
        )
        .unwrap();
        let project = Project::read(root, None, &list, &patterns, true).unwrap();
        assert_eq!(project.skipped, 0);
        assert_eq!(project.paths.len(), 3);
    }

    #[test]
    fn links_inside_the_workspace_are_sources_and_links_outside_are_not() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("work");
        fs::create_dir_all(root.join("ip/rtl")).unwrap();
        fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        fs::write(root.join("ip/rtl/a.sv"), "module a; endmodule").unwrap();
        fs::write(tmp.path().join("elsewhere/b.sv"), "module b; endmodule").unwrap();
        #[cfg(unix)]
        let link = |target: &Path, link: &Path| std::os::unix::fs::symlink(target, link);
        // Junctions need no privilege and are links to the same checks.
        #[cfg(windows)]
        let link = |target: &Path, link: &Path| {
            std::os::windows::fs::symlink_dir(target, link).or_else(|_| {
                let status = std::process::Command::new("cmd")
                    .arg("/C")
                    .arg("mklink")
                    .arg("/J")
                    .arg(link)
                    .arg(target)
                    .output()?
                    .status;
                status
                    .success()
                    .then_some(())
                    .ok_or_else(|| std::io::Error::other("mklink failed"))
            })
        };
        if link(&root.join("ip").join("rtl"), &root.join("rtl")).is_err() {
            eprintln!("skipped: this account cannot create symbolic links");
            return;
        }
        link(&tmp.path().join("elsewhere"), &root.join("escape")).unwrap();
        let patterns = ["*.sv".to_string()];
        assert_eq!(source_path_problem(&root, &root.join("rtl")), None);
        assert!(read_source(&root, &root.join("rtl/a.sv"), &patterns, 99).is_some());
        let problem = source_path_problem(&root, &root.join("escape")).unwrap();
        assert!(problem.contains("“escape”"), "{problem}");
        assert!(read_source(&root, &root.join("escape/b.sv"), &patterns, 99).is_none());
        // One pass shares its folder checks: a checked folder never vouches
        // for a link out of the workspace, before or after it.
        let mut checks = SourceChecks::default();
        for _ in 0..2 {
            for (file, readable) in [
                ("rtl/a.sv", true),
                ("escape/b.sv", false),
                ("ip/rtl/a.sv", true),
            ] {
                let read = read_source_with(&root, &root.join(file), &patterns, 99, &mut checks);
                assert_eq!(read.is_some(), readable, "{file}");
            }
        }
    }

    #[test]
    fn absolute_list_entries_may_spell_the_workspace_another_way() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Project");
        fs::create_dir_all(root.join("Rtl")).unwrap();
        fs::write(root.join("Rtl/top.sv"), "module top; endmodule").unwrap();
        // A remote host's root is canonical; lists name a linked spelling.
        // On Windows a different letter case is the same folder.
        #[cfg(windows)]
        let alias = PathBuf::from(root.to_string_lossy().to_lowercase());
        #[cfg(unix)]
        let alias = {
            let alias = tmp.path().join("alias");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            alias
        };
        let list = root.join("Rtl/top.f");
        fs::write(
            &list,
            format!(
                "{}\n{}\n",
                alias.join("Rtl/top.sv").display(),
                alias.join("Rtl/missing.sv").display()
            ),
        )
        .unwrap();
        let patterns = ["*.sv".to_string()];
        let project = Project::read(&root, None, &list, &patterns, true).unwrap();
        assert!(!project.relocated);
        assert_eq!(project.skipped, 0);
        assert_eq!(project.paths.len(), 2);
        assert!(project.paths[0].ends_with("Rtl/top.sv"));
        assert!(project.paths.iter().all(|p| p.starts_with(&root)));
        assert_eq!(
            workspace_spelling(&root, &alias.join("Rtl")),
            Some(root.join("Rtl"))
        );
        assert_eq!(workspace_spelling(&root, tmp.path()), None);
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
