//! Workspace sources still to send to a Wasm language provider. The worker
//! reads them between requests, so the open file is served first. Files the
//! focused document includes, transitively, and its header or source
//! counterpart go before the rest; the rest go nearest folder first, which
//! also decides what fits when the workspace exceeds the index budget.
//! Large files the focus does not need wait until input pauses: one parse
//! cannot be interrupted by a keystroke.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// Include chains followed for the focused document. Bounds the files read
/// before its first request in a header-heavy tree.
const MAX_CHAINED: usize = 512;

#[derive(Default)]
pub(crate) struct IndexQueue {
    /// Paths in background order; `next` is the first not yet taken.
    order: Vec<PathBuf>,
    next: usize,
    /// Paths the focused document needs before its requests are served.
    urgent: VecDeque<PathBuf>,
    pending: HashSet<PathBuf>,
    /// Pending paths by lower-case file name, and by lower-case stem.
    by_name: HashMap<String, Vec<PathBuf>>,
    by_stem: HashMap<String, Vec<PathBuf>>,
    /// Paths read for the focus, whose own includes are followed.
    chained: HashSet<PathBuf>,
    /// The focus includes more files than `MAX_CHAINED`.
    capped: bool,
    /// Large files put back until input pauses, still pending.
    big: VecDeque<PathBuf>,
    deferred: HashSet<PathBuf>,
    focus: Option<PathBuf>,
    /// What the focused document includes, for files queued after it.
    focus_includes: Vec<String>,
    /// Paths whose old contents the guest still holds from before a rescan.
    pub(crate) previous: HashSet<String>,
    /// A document request was answered before every file was read.
    pub(crate) served_early: bool,
}

impl IndexQueue {
    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Whether `pop` has something to give: deferred large files only when
    /// `big` allows them.
    pub(crate) fn ready(&self, big: bool) -> bool {
        if big {
            !self.pending.is_empty()
        } else {
            self.pending.len() > self.deferred.len()
        }
    }

    /// Every file the focused document includes is read, as far as its
    /// include chain was followed.
    pub(crate) fn focus_complete(&mut self) -> bool {
        !self.has_urgent() && !self.capped
    }

    /// Put back a large file taken by `pop`, until `pop` is allowed large
    /// files again.
    pub(crate) fn defer(&mut self, path: PathBuf) {
        self.pending.insert(path.clone());
        if self.deferred.insert(path.clone()) {
            self.big.push_back(path);
        }
    }

    /// Forget every queued path. Contents the guest holds from before stay
    /// listed in `previous` until the caller closes them.
    pub(crate) fn clear(&mut self) {
        let previous = std::mem::take(&mut self.previous);
        let focus = self.focus.take();
        let focus_includes = std::mem::take(&mut self.focus_includes);
        *self = Self {
            previous,
            focus,
            focus_includes,
            ..Self::default()
        };
    }

    /// Queue paths behind those already queued, nearest the focus first.
    pub(crate) fn push(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut fresh: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| !self.pending.contains(p))
            .collect();
        let mut seen = HashSet::new();
        fresh.retain(|p| seen.insert(p.clone()));
        if let Some(dir) = self.focus.as_ref().and_then(|f| f.parent()) {
            // Stable: equally near paths keep the scan order.
            fresh.sort_by_cached_key(|p| std::cmp::Reverse(affinity(p, dir)));
        }
        for path in fresh {
            if let Some(name) = file_name(&path) {
                if let Some(stem) = stem(&name) {
                    self.by_stem
                        .entry(stem.to_owned())
                        .or_default()
                        .push(path.clone());
                }
                self.by_name.entry(name).or_default().push(path.clone());
            }
            self.pending.insert(path.clone());
            self.order.push(path);
        }
        if let Some(focus) = self.focus.clone() {
            self.promote_focus(&focus);
            let includes = std::mem::take(&mut self.focus_includes);
            self.promote_includes(&focus, &includes);
            self.focus_includes = includes;
        }
        // Taken paths are no longer needed at the front.
        if self.next > 4096 && self.next * 2 > self.order.len() {
            self.order.drain(..self.next);
            self.next = 0;
        }
    }

    /// Put a newly focused document's dependencies first. `text` is its
    /// open contents when known; a document read from disk is followed when
    /// its turn comes.
    pub(crate) fn set_focus(&mut self, path: &Path, text: Option<&str>) {
        if self.focus.as_deref() != Some(path) {
            self.focus_includes.clear();
        }
        self.focus = Some(path.to_owned());
        self.promote_focus(path);
        if let Some(text) = text {
            self.focus_includes = include_paths(text);
            let includes = std::mem::take(&mut self.focus_includes);
            self.promote_includes(path, &includes);
            self.focus_includes = includes;
        }
    }

    fn promote_focus(&mut self, focus: &Path) {
        if self.pending.contains(focus) && self.chained.insert(focus.to_owned()) {
            self.urgent.push_back(focus.to_owned());
        }
        // The header of a source file or the source of a header.
        let Some(name) = file_name(focus) else { return };
        let Some(stem) = stem(&name) else { return };
        let Some(dir) = focus.parent() else { return };
        let header = is_header(&name);
        let candidates: Vec<PathBuf> = self
            .by_stem
            .get(stem)
            .into_iter()
            .flatten()
            .filter(|p| {
                self.pending.contains(*p) && file_name(p).is_some_and(|n| is_header(&n) != header)
            })
            .cloned()
            .collect();
        if let Some(path) = nearest(candidates, dir).into_iter().next() {
            self.chain(path);
        }
    }

    /// Promote the files that `from` includes.
    fn promote_includes(&mut self, from: &Path, includes: &[String]) {
        let Some(dir) = from.parent() else { return };
        for include in includes {
            let Some(name) = file_name(Path::new(include)) else {
                continue;
            };
            let suffix = include.to_ascii_lowercase();
            let candidates: Vec<PathBuf> = self
                .by_name
                .get(&name)
                .into_iter()
                .flatten()
                .filter(|p| self.pending.contains(*p) && ends_with_path(p, &suffix))
                .cloned()
                .collect();
            for path in nearest(candidates, dir) {
                self.chain(path);
            }
        }
    }

    fn chain(&mut self, path: PathBuf) {
        if self.chained.contains(&path) {
            return;
        }
        if self.chained.len() >= MAX_CHAINED {
            self.capped = true;
            return;
        }
        self.chained.insert(path.clone());
        self.urgent.push_back(path);
    }

    /// Whether files the focused document needs are still unread.
    pub(crate) fn has_urgent(&mut self) -> bool {
        while let Some(front) = self.urgent.front() {
            if self.pending.contains(front) {
                return true;
            }
            self.urgent.pop_front();
        }
        false
    }

    /// The next path to read; deferred large files only when `big`. `true`
    /// marks one read for the focus: pass its contents to `read`.
    pub(crate) fn pop(&mut self, big: bool) -> Option<(PathBuf, bool)> {
        while let Some(path) = self.urgent.pop_front() {
            if self.take(&path) {
                return Some((path, true));
            }
        }
        while let Some(path) = self.order.get(self.next).cloned() {
            self.next += 1;
            if self.take(&path) {
                let chained = self.chained.contains(&path);
                return Some((path, chained));
            }
        }
        while big && let Some(path) = self.big.pop_front() {
            if self.take(&path) {
                let chained = self.chained.contains(&path);
                return Some((path, chained));
            }
        }
        None
    }

    fn take(&mut self, path: &Path) -> bool {
        self.deferred.remove(path);
        self.pending.remove(path)
    }

    /// A path taken by `pop` was read: follow its includes when it was read
    /// for the focus.
    pub(crate) fn read(&mut self, path: &Path, chained: bool, text: &str) {
        if chained {
            self.promote_includes(path, &include_paths(text));
        }
    }
}

/// `#include` and `#import` paths, in order.
pub(crate) fn include_paths(text: &str) -> Vec<String> {
    include_lines(text)
        .into_iter()
        .map(|mut line| line.split_off(1))
        .collect()
}

/// `#include` and `#import` paths after their opening quote or bracket.
pub(crate) fn include_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        // C directives, and `include of Verilog.
        let Some(rest) = line.trim_start().strip_prefix(['#', '`']) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest
            .strip_prefix("include_next")
            .or_else(|| rest.strip_prefix("include"))
            .or_else(|| rest.strip_prefix("import"))
        else {
            continue;
        };
        let rest = rest.trim_start();
        let close = match rest.chars().next() {
            Some('"') => '"',
            Some('<') => '>',
            _ => continue,
        };
        if let Some(end) = rest[1..].find(close) {
            let path = rest[1..1 + end].trim().replace('\\', "/");
            if !path.is_empty() {
                out.push(format!("{}{path}", &rest[..1]));
            }
        }
    }
    out
}

fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().to_ascii_lowercase())
}

pub(crate) fn is_header(name: &str) -> bool {
    matches!(
        name.rsplit_once('.').map(|(_, e)| e),
        Some("h" | "hpp" | "hh" | "hxx" | "h++" | "inl" | "ipp" | "tpp" | "tcc")
    )
}

fn stem(name: &str) -> Option<&str> {
    name.rsplit_once('.')
        .map(|(s, _)| s)
        .filter(|s| !s.is_empty())
}

/// Whether `path` ends with the `/`-separated, lower-case `suffix`.
pub(crate) fn ends_with_path(path: &Path, suffix: &str) -> bool {
    let mut parts = path.components().rev();
    suffix
        .rsplit('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .all(|want| {
            parts.next().is_some_and(|c| {
                want == ".." || c.as_os_str().to_string_lossy().eq_ignore_ascii_case(want)
            })
        })
}

/// Shared leading components of a path and a folder.
pub(crate) fn affinity(path: &Path, dir: &Path) -> usize {
    path.components()
        .zip(dir.components())
        .take_while(|(a, b)| a == b)
        .count()
}

/// The candidates sharing the most folders with `dir`.
fn nearest(mut candidates: Vec<PathBuf>, dir: &Path) -> Vec<PathBuf> {
    let best = candidates.iter().map(|p| affinity(p, dir)).max();
    candidates.retain(|p| Some(affinity(p, dir)) == best);
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(root: &Path, names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|n| root.join(n)).collect()
    }

    fn drain(q: &mut IndexQueue, texts: &HashMap<PathBuf, &str>) -> Vec<PathBuf> {
        let mut out = Vec::new();
        while let Some((path, chained)) = q.pop(false) {
            if let Some(text) = texts.get(&path) {
                q.read(&path, chained, text);
            }
            out.push(path);
        }
        out
    }

    #[test]
    fn include_paths_reads_directives() {
        let text = "#include \"a/b.h\"\n  #  include <vector>\n#include_next <c.h>\n#import \"d.h\"\n#define X \"e.h\"\n// #include \"f.h\" is skipped\n#include MACRO\n";
        assert_eq!(include_paths(text), ["a/b.h", "vector", "c.h", "d.h"]);
    }

    #[test]
    fn focus_dependencies_first_then_nearest_folders() {
        let root = Path::new("/w");
        let mut q = IndexQueue::default();
        q.set_focus(&root.join("app/src/main.cpp"), None);
        q.push(paths(
            root,
            &[
                "other/zeta.c",
                "lib/include/util/str.h",
                "app/src/widget.cpp",
                "lib/src/str.cpp",
                "app/include/main.h",
                "app/src/main.cpp",
                "third/deep.h",
                "other/str.h",
            ],
        ));
        let texts = HashMap::from([
            (root.join("app/src/main.cpp"), "#include \"util/str.h\"\n"),
            (root.join("lib/include/util/str.h"), "#include <deep.h>\n"),
        ]);
        let order = drain(&mut q, &texts);
        let order: Vec<String> = order
            .iter()
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        // The focus, its counterpart, then its include chain (not the other
        // str.h, which does not end with util/str.h); then by folder.
        assert_eq!(
            order,
            [
                "app/src/main.cpp",
                "app/include/main.h",
                "lib/include/util/str.h",
                "third/deep.h",
                "app/src/widget.cpp",
                "other/zeta.c",
                "lib/src/str.cpp",
                "other/str.h",
            ]
        );
    }

    #[test]
    fn open_text_promotes_and_urgent_tracks_progress() {
        let root = Path::new("/w");
        let mut q = IndexQueue::default();
        q.push(paths(root, &["a.c", "b.c", "inc/x.h", "inc/y.h"]));
        assert!(!q.has_urgent());
        q.set_focus(&root.join("b.c"), Some("#include \"x.h\"\n"));
        assert!(q.has_urgent());
        assert_eq!(q.pop(false), Some((root.join("b.c"), true)));
        assert!(q.has_urgent());
        assert_eq!(q.pop(false), Some((root.join("inc/x.h"), true)));
        assert!(!q.has_urgent());
        assert_eq!(q.pop(false), Some((root.join("a.c"), false)));
        assert_eq!(q.pop(false), Some((root.join("inc/y.h"), false)));
        assert_eq!(q.pop(false), None);
    }

    #[test]
    fn deferred_files_wait_for_permission_and_urgency_overrides() {
        let root = Path::new("/w");
        let mut q = IndexQueue::default();
        q.push(paths(root, &["big.c", "big.h", "small.c"]));
        let (big, _) = q.pop(false).unwrap();
        assert_eq!(big, root.join("big.c"));
        q.defer(big.clone());
        let (header, _) = q.pop(false).unwrap();
        q.defer(header);
        assert_eq!(q.pop(false), Some((root.join("small.c"), false)));
        // Only deferred files are left.
        assert!(!q.ready(false) && q.ready(true) && !q.is_empty());
        assert_eq!(q.pop(false), None);
        // The focus needs big.h: it is urgent again, deferred or not.
        q.set_focus(&root.join("main.c"), Some("#include \"big.h\"\n"));
        assert!(!q.focus_complete());
        assert_eq!(q.pop(false), Some((root.join("big.h"), true)));
        assert!(q.focus_complete());
        assert_eq!(q.pop(true), Some((big, false)));
        assert!(q.is_empty() && !q.ready(true));
    }

    #[test]
    fn includes_queued_after_the_focus_are_promoted() {
        let root = Path::new("/w");
        let mut q = IndexQueue::default();
        q.set_focus(&root.join("main.c"), Some("#include \"late.h\"\n"));
        assert!(q.focus_complete());
        q.push(paths(root, &["a.c", "late.h"]));
        assert!(!q.focus_complete());
        assert_eq!(q.pop(false), Some((root.join("late.h"), true)));
        assert!(q.focus_complete());
    }

    #[test]
    fn a_capped_include_chain_is_not_complete() {
        let root = Path::new("/w");
        let mut q = IndexQueue::default();
        let names: Vec<String> = (0..=MAX_CHAINED).map(|i| format!("h{i}.h")).collect();
        q.push(names.iter().map(|n| root.join(n)));
        let text: String = names
            .iter()
            .map(|n| format!("#include \"{n}\"\n"))
            .collect();
        q.set_focus(&root.join("main.c"), Some(&text));
        while q.has_urgent() {
            q.pop(false);
        }
        assert!(!q.focus_complete());
    }

    #[test]
    fn counterpart_is_the_nearest_of_the_other_kind() {
        let root = Path::new("/w");
        let mut q = IndexQueue::default();
        q.push(paths(
            root,
            &["p/main.c", "q/main.c", "p/sub/main.h", "q/main.h"],
        ));
        q.set_focus(&root.join("p/main.c"), None);
        assert_eq!(q.pop(false), Some((root.join("p/main.c"), true)));
        assert_eq!(q.pop(false), Some((root.join("p/sub/main.h"), true)));
        assert!(!q.has_urgent());
    }

    #[test]
    fn duplicates_and_cleared_queues() {
        let root = Path::new("/w");
        let mut q = IndexQueue::default();
        q.push(paths(root, &["a.c", "a.c", "b.c"]));
        q.push(paths(root, &["b.c"]));
        assert_eq!(drain(&mut q, &HashMap::new()).len(), 2);
        q.push(paths(root, &["a.c"]));
        q.previous.insert("file:///w/a.c".into());
        q.clear();
        assert!(q.is_empty());
        assert!(q.previous.contains("file:///w/a.c"));
    }
}
