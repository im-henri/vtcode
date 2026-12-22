//! Finds what an open source relates to, where the files live: this computer
//! or the headless service of a remote workspace. One question covers the
//! project a file belongs to, its settings, everything it includes and its
//! header or source counterpart, so a slow link pays for a single round trip.
//! Nothing is read because it merely shares a folder with the open file. The
//! only wider look is a text search for one name the user asked about.
use super::projects::{self, Choice, SourceChecks};
use crate::background::CancellationToken;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "lsp_wasm_hdl.rs"]
mod hdl;
#[path = "lsp_wasm_settings.rs"]
mod settings;
#[cfg(test)]
#[path = "lsp_wasm_related_tests.rs"]
mod tests;

/// Files one include chain may reach.
const MAX_CHAIN: usize = 3000;
/// Files a search may return, by how much of each one the answer needs.
const MAX_USES: usize = 400;
const MAX_EVERYWHERE: usize = 1500;
const MAX_DEFINITIONS: usize = 24;
/// A top level can instantiate this many different modules.
const MAX_UNITS: usize = 400;
const MAX_TEXT: usize = 80;
const MAX_HEADERS: usize = 5000;
/// Names listed for a project before the rest is left out.
const MAX_NAMES: usize = 300_000;
/// How long the names of a project stay known without a change notice.
const NAMES_AGE: Duration = Duration::from_secs(60);
const SEARCH_TIME: Duration = Duration::from_secs(8);
/// A definition outside every related project is looked for this much longer.
const WIDE_SEARCH_TIME: Duration = Duration::from_secs(4);
const LISTING_TIME: Duration = Duration::from_secs(3);
/// Hardware sources have no project file to narrow the search by.
const HDL_LISTING_TIME: Duration = Duration::from_secs(8);
/// The coarsest file times in use are FAT's, at two seconds.
const SETTLE_TIME: Duration = Duration::from_secs(2);

/// Size and modification time: unchanged files are not read or sent again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stamp(pub u64, pub u64);

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        let time = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64);
        Self(meta.len(), time)
    }

    /// Whether a later write is sure to change the stamp. File systems round
    /// times, so a file written moments ago can change without showing it.
    /// Check this before reading what is remembered under the stamp.
    fn settled(self) -> bool {
        std::time::UNIX_EPOCH
            .checked_add(Duration::from_nanos(self.1) + SETTLE_TIME)
            .is_some_and(|t| t <= std::time::SystemTime::now())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Look {
    /// Files that seem to define the word.
    Definitions,
    /// Every file with the word in it.
    Uses,
    /// Files containing the text, in any letter case.
    Text,
    /// Files with an include directive that names this file.
    Includes,
    /// Like `Uses`, and also in projects that include from where the words
    /// are found: a library function is used by programs far away.
    Everywhere,
    /// The names of all headers in reach. None of them is loaded.
    Headers,
    /// Hardware sources that seem to instantiate the named modules.
    Instances,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Search {
    pub look: Look,
    pub words: Vec<String>,
}

/// An open document. Its unsaved include lines count, not those on disk.
#[derive(Clone, Debug)]
pub(crate) struct Seed {
    pub path: PathBuf,
    pub includes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub stamp: Stamp,
    /// What its includes resolved to, as reported by the last answer.
    pub links: u32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Ask {
    /// The file whose project and choices are reported.
    pub focus: Option<PathBuf>,
    pub seeds: Vec<Seed>,
    /// More files to load, with what they include.
    pub starts: Vec<PathBuf>,
    pub search: Option<Search>,
    /// Sources the guest already has.
    pub have: Vec<(PathBuf, Held)>,
    pub have_settings: Vec<(PathBuf, Stamp)>,
    /// Folders and lists the user picked. They replace detected projects.
    pub picked: Vec<Choice>,
    pub patterns: Vec<String>,
    pub list_patterns: Vec<String>,
    pub settings: Vec<String>,
    /// Files may have changed: forget folder listings and check every
    /// source in `have`.
    pub fresh: bool,
    /// Bytes of text in one answer.
    pub budget: usize,
    /// How long a search may look beyond related projects, in milliseconds.
    /// The next one goes on faster: words of files read are remembered.
    pub patience: u32,
    /// Hardware sources: the workspace is one design, bound by module names.
    pub hdl: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Root {
    pub path: PathBuf,
    pub list: bool,
    pub settings: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) struct Found {
    pub path: PathBuf,
    /// Index into `Answer::roots`.
    pub root: u32,
    pub stamp: Stamp,
    /// None when the guest's copy is current, or for an open document.
    pub text: Option<String>,
    /// Include spellings, opening quote or bracket first, and the files they
    /// name as indexes into `Answer::targets`. None when unchanged.
    pub links: Option<Vec<(String, u32)>>,
    pub links_hash: u32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Answer {
    /// The focused file's project, as an index into `roots`.
    pub scope: Option<u32>,
    pub choices: Vec<Choice>,
    pub roots: Vec<Root>,
    pub targets: Vec<PathBuf>,
    pub files: Vec<Found>,
    /// Sources in `have` that no longer exist or cannot be read.
    pub gone: Vec<PathBuf>,
    /// Settings files that changed.
    pub settings: Vec<(PathBuf, Stamp, String)>,
    /// What `search` found. Ask for these as `starts` while `more`.
    pub matched: Vec<PathBuf>,
    /// Text was left out to keep the answer small: ask again.
    pub more: bool,
    /// A limit was reached: results may be incomplete.
    pub limited: bool,
    /// Entries of the picked list without a source.
    pub skipped: u32,
    /// The picked list names no source at all.
    pub unusable: bool,
}

// ── What is known about folders and files between questions ────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    File,
    Dir,
    Link,
}

#[derive(Default)]
struct Listing {
    /// Names as spelled on disk; on Windows by their lower-case form.
    names: FxHashMap<String, (Option<Box<str>>, Entry)>,
}

struct Facts {
    stamp: Stamp,
    includes: Arc<Vec<String>>,
}

struct Names {
    made: Instant,
    limited: bool,
    paths: Arc<Vec<PathBuf>>,
    by_name: Arc<FxHashMap<String, Vec<u32>>>,
}

/// Which words a source has, as a Bloom filter of about 200 bytes. Most
/// files of a large workspace do not have the word of the next search, and
/// checking that they are unchanged costs a tenth of reading them.
struct Words {
    stamp: Stamp,
    bits: Box<[u64]>,
}

impl Words {
    fn of(stamp: Stamp, text: &[u8]) -> Self {
        let mut hashes: Vec<u64> = text
            .split(|b| !is_word(*b))
            .filter(|w| w.first().is_some_and(|b| !b.is_ascii_digit()))
            .map(word_hash)
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        let mut bits = vec![0u64; (hashes.len() * 12 / 64 + 1).next_power_of_two()];
        for hash in hashes {
            for at in probes(hash, bits.len()) {
                bits[at / 64] |= 1 << (at % 64);
            }
        }
        Self {
            stamp,
            bits: bits.into(),
        }
    }

    /// `false` is certain.
    fn may_have(&self, hash: u64) -> bool {
        probes(hash, self.bits.len()).all(|at| self.bits[at / 64] & (1 << (at % 64)) != 0)
    }
}

fn word_hash(word: &[u8]) -> u64 {
    let hash = word.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    });
    (hash ^ (hash >> 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn probes(hash: u64, words: usize) -> impl Iterator<Item = usize> {
    let (a, b) = (hash as u32 as usize, (hash >> 32) as usize | 1);
    (0..4).map(move |i| a.wrapping_add(b.wrapping_mul(i)) & (words * 64 - 1))
}

/// Shared by all questions about one workspace. Sources are remembered by
/// their include lines and a trace of their words, never by their text.
#[derive(Default)]
struct Known {
    facts: FxHashMap<PathBuf, Facts>,
    words: FxHashMap<PathBuf, Arc<Words>>,
    listings: FxHashMap<PathBuf, Arc<Listing>>,
    listed: Option<Instant>,
    /// By folder, and whether it lists what walks normally skip.
    names: FxHashMap<(PathBuf, bool), Names>,
    settings: FxHashMap<PathBuf, (Stamp, Arc<settings::Settings>)>,
}

fn known(root: &Path) -> Arc<Mutex<Known>> {
    static KNOWN: Mutex<Vec<(PathBuf, Arc<Mutex<Known>>)>> = Mutex::new(Vec::new());
    let mut all = KNOWN.lock().unwrap();
    if let Some(at) = all.iter().position(|(p, _)| p == root) {
        let entry = all.remove(at);
        let found = entry.1.clone();
        all.push(entry);
        return found;
    }
    if all.len() >= 4 {
        all.remove(0);
    }
    let fresh = Arc::<Mutex<Known>>::default();
    all.push((root.to_owned(), fresh.clone()));
    fresh
}

/// Letter case does not tell files apart on Windows.
fn fold(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_owned()
    }
}

struct Gather<'a> {
    root: &'a Path,
    ask: &'a Ask,
    cancel: &'a CancellationToken,
    known: Arc<Mutex<Known>>,
    checks: SourceChecks,
    lists: Vec<(PathBuf, FxHashSet<PathBuf>)>,
    project_of: FxHashMap<PathBuf, (PathBuf, bool)>,
    resolved: FxHashMap<(PathBuf, String), Option<PathBuf>>,
    answer: Answer,
    targets: FxHashMap<PathBuf, u32>,
    root_ids: FxHashMap<PathBuf, u32>,
    dirs_of: FxHashMap<PathBuf, Arc<Vec<PathBuf>>>,
    /// Projects reached since this was last cleared.
    touched: FxHashSet<PathBuf>,
    have: FxHashMap<&'a Path, Held>,
    bytes: usize,
}

/// `None` when cancelled.
pub(crate) fn gather(root: &Path, ask: &Ask, cancel: &CancellationToken) -> Option<Answer> {
    let known = known(root);
    {
        let mut known = known.lock().unwrap();
        // A folder created a moment ago must be seen without a change
        // notice too, so listings are only shared by neighbouring questions.
        if ask.fresh
            || known
                .listed
                .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
        {
            known.listings.clear();
            known.listed = Some(Instant::now());
        }
        if ask.fresh {
            known.names.clear();
        }
        if known.facts.len() > 40_000 {
            known.facts.clear();
        }
        if known.words.len() > MAX_NAMES {
            known.words.clear();
        }
    }
    let mut gather = Gather {
        root,
        ask,
        cancel,
        known,
        checks: SourceChecks::default(),
        lists: Vec::new(),
        project_of: FxHashMap::default(),
        resolved: FxHashMap::default(),
        answer: Answer::default(),
        targets: FxHashMap::default(),
        root_ids: FxHashMap::default(),
        dirs_of: FxHashMap::default(),
        touched: FxHashSet::default(),
        have: ask.have.iter().map(|(p, h)| (p.as_path(), *h)).collect(),
        bytes: 0,
    };
    gather.run();
    (!cancel.is_cancelled()).then_some(gather.answer)
}

struct Visit {
    path: PathBuf,
    /// Include lines of an open document.
    open: Option<Vec<String>>,
}

impl Gather<'_> {
    fn run(&mut self) {
        for choice in &self.ask.picked {
            if let Choice::List(list) = choice
                && let Some(project) =
                    projects::Project::read(self.root, None, list, &self.ask.patterns, true)
            {
                self.lists
                    .push((list.clone(), project.paths.into_iter().collect()));
            }
        }
        if let Some(focus) = self.ask.focus.clone() {
            let (path, list) = self.project(&focus);
            self.answer.scope = Some(self.root_id(&path, list));
            self.answer.choices = projects::choices(self.root, &focus, &self.ask.list_patterns);
        } else {
            for choice in &self.ask.picked {
                self.root_id(choice.path(), matches!(choice, Choice::List(_)));
            }
        }
        let mut queue: VecDeque<Visit> = VecDeque::new();
        let mut seen: FxHashSet<PathBuf> = FxHashSet::default();
        // The focused document's chain goes first.
        let mut seeds: Vec<&Seed> = self.ask.seeds.iter().collect();
        seeds.sort_by_key(|s| Some(&s.path) != self.ask.focus.as_ref());
        // Projects to search: those the focused file includes from, and
        // open ones that include from the focused file's project.
        let own = self
            .answer
            .scope
            .map(|i| self.answer.roots[i as usize].path.clone());
        let mut related: Vec<PathBuf> = Vec::new();
        for seed in seeds {
            self.touched.clear();
            seen.insert(seed.path.clone());
            queue.push_back(Visit {
                path: seed.path.clone(),
                open: Some(seed.includes.clone()),
            });
            if !self.ask.hdl
                && let Some(other) = self.counterpart(&seed.path)
                && !self.ask.seeds.iter().any(|s| s.path == other)
                && seen.insert(other.clone())
            {
                queue.push_back(Visit {
                    path: other,
                    open: None,
                });
            }
            self.follow(&mut queue, &mut seen);
            if own.is_none() || Some(&seed.path) == self.ask.focus.as_ref() {
                related.extend(self.touched.iter().cloned());
            } else if own.as_ref().is_some_and(|own| self.touched.contains(own)) {
                related.push(self.project(&seed.path).0);
            }
        }
        related.sort();
        let mut starts = self.ask.starts.clone();
        if self.ask.hdl && self.ask.search.is_none() {
            starts.extend(self.picked_sources());
        }
        if let Some(search) = &self.ask.search {
            let found = self.search(search, related);
            self.answer.matched = found.clone();
            if search.look != Look::Headers {
                starts.extend(found);
            }
        }
        for path in starts {
            if seen.insert(path.clone()) {
                queue.push_back(Visit { path, open: None });
            }
            self.follow(&mut queue, &mut seen);
        }
        if self.ask.fresh {
            for (path, _) in &self.ask.have {
                if seen.insert(path.clone()) {
                    self.load(&Visit {
                        path: path.clone(),
                        open: None,
                    });
                }
            }
        }
    }

    fn follow(&mut self, queue: &mut VecDeque<Visit>, seen: &mut FxHashSet<PathBuf>) {
        while let Some(visit) = queue.pop_front() {
            if self.cancel.is_cancelled() {
                return;
            }
            for target in self.load(&visit) {
                if seen.contains(&target) {
                    continue;
                }
                if seen.len() >= MAX_CHAIN + self.ask.have.len() {
                    self.answer.limited = true;
                    continue;
                }
                seen.insert(target.clone());
                queue.push_back(Visit {
                    path: target,
                    open: None,
                });
            }
        }
    }

    /// Report one file and return what it includes.
    fn load(&mut self, visit: &Visit) -> Vec<PathBuf> {
        let path = &visit.path;
        let held = self.have.get(path.as_path()).copied();
        let mut stamp = Stamp::default();
        let mut text = None;
        let includes = if let Some(open) = &visit.open {
            Arc::new(open.clone())
        } else {
            let Some(now) = std::fs::metadata(path)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| Stamp::of(&m))
            else {
                if held.is_some() {
                    self.answer.gone.push(path.clone());
                }
                return Vec::new();
            };
            stamp = now;
            let current = held.is_some_and(|h| h.stamp == now);
            let remembered = self
                .known
                .lock()
                .unwrap()
                .facts
                .get(path)
                .filter(|f| f.stamp == now)
                .map(|f| f.includes.clone());
            // Full answers still follow the chain of what is remembered.
            let full = self.bytes >= self.ask.budget;
            if !current && full {
                self.answer.more = true;
            }
            match remembered {
                Some(includes) if current || full => {
                    if full && !current {
                        return Vec::new();
                    }
                    includes
                }
                _ => {
                    if full && !current {
                        return Vec::new();
                    }
                    let settled = now.settled();
                    let Some(read) = self.read(path) else {
                        if held.is_some() {
                            self.answer.gone.push(path.clone());
                        }
                        return Vec::new();
                    };
                    let includes = Arc::new(super::queue::include_lines(&read));
                    if settled {
                        self.known.lock().unwrap().facts.insert(
                            path.clone(),
                            Facts {
                                stamp: now,
                                includes: includes.clone(),
                            },
                        );
                    }
                    if !current {
                        self.bytes += read.len();
                        text = Some(read);
                    }
                    includes
                }
            }
        };
        let dir = path.parent().unwrap_or(self.root).to_owned();
        let mut links = Vec::with_capacity(includes.len());
        let mut targets = Vec::new();
        let mut hash = 0x811c_9dc5u32;
        for spelled in includes.iter() {
            let Some(target) = self.resolve(path, &dir, spelled) else {
                continue;
            };
            for byte in spelled
                .bytes()
                .chain(target.as_os_str().as_encoded_bytes().iter().copied())
            {
                hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
            }
            let next = self.targets.len() as u32;
            let id = *self.targets.entry(target.clone()).or_insert_with(|| {
                self.answer.targets.push(target.clone());
                next
            });
            links.push((spelled.clone(), id));
            let (project, _) = self.project(&target);
            self.touched.insert(project);
            targets.push(target);
        }
        let (project, list) = self.project(path);
        let root = self.root_id(&project, list);
        self.touched.insert(project);
        self.answer.files.push(Found {
            path: path.clone(),
            root,
            stamp,
            text,
            links: held
                .is_none_or(|h| h.links != hash || visit.open.is_some())
                .then_some(links),
            links_hash: hash,
        });
        targets
    }

    fn read(&mut self, path: &Path) -> Option<String> {
        // What a source includes may have any name: `list.def`, `table.inc`.
        let name = path.file_name()?.to_string_lossy().into_owned();
        projects::read_source_with(
            self.root,
            path,
            std::slice::from_ref(&name),
            super::MAX_SOURCE,
            &mut self.checks,
        )
    }

    // ── Folders ────────────────────────────────────────────────────────

    fn listing(&self, dir: &Path) -> Arc<Listing> {
        if let Some(known) = self.known.lock().unwrap().listings.get(dir) {
            return known.clone();
        }
        let mut listing = Listing::default();
        // A folder its parent does not list needs no look of its own.
        let present = dir == self.root
            || dir.parent().zip(dir.file_name()).is_some_and(|(up, name)| {
                up.starts_with(self.root)
                    && self
                        .listing(up)
                        .names
                        .contains_key(&fold(&name.to_string_lossy()))
            });
        if present && let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.take(20_000).flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let kind = match entry.file_type() {
                    Ok(t) if t.is_file() => Entry::File,
                    Ok(t) if t.is_dir() => Entry::Dir,
                    _ => Entry::Link,
                };
                let folded = fold(&name);
                let spelled = (folded != name).then(|| name.into_boxed_str());
                listing.names.insert(folded, (spelled, kind));
            }
        }
        let listing = Arc::new(listing);
        self.known
            .lock()
            .unwrap()
            .listings
            .insert(dir.to_owned(), listing.clone());
        listing
    }

    /// The file `relative` names from `dir`, as spelled on disk.
    fn find(&self, dir: &Path, relative: &str) -> Option<PathBuf> {
        let mut at = dir.to_owned();
        let mut kind = Entry::Dir;
        for part in relative.split('/') {
            match part {
                "" | "." => continue,
                ".." => {
                    if at == self.root || !at.pop() {
                        return None;
                    }
                    kind = Entry::Dir;
                    continue;
                }
                _ => {}
            }
            if kind == Entry::File {
                return None;
            }
            let folded = fold(part);
            let listing = self.listing(&at);
            let (spelled, found) = listing.names.get(&folded)?;
            at.push(spelled.as_deref().unwrap_or(&folded));
            kind = *found;
        }
        match kind {
            Entry::File => Some(at),
            Entry::Link if at.is_file() => Some(at),
            _ => None,
        }
    }

    fn has(&self, dir: &Path, name: &str) -> bool {
        self.listing(dir).names.contains_key(&fold(name))
    }

    fn folders(&self, dir: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .listing(dir)
            .names
            .iter()
            .filter(|(name, (_, kind))| {
                *kind != Entry::File
                    && !name.starts_with('.')
                    && !crate::extension_wasm::skipped_workspace_dir(name)
            })
            .map(|(name, (spelled, _))| dir.join(spelled.as_deref().unwrap_or(name)))
            .collect();
        out.sort();
        out
    }

    // ── Projects ───────────────────────────────────────────────────────

    /// The folder or list a source belongs to.
    fn project(&mut self, path: &Path) -> (PathBuf, bool) {
        let dir = path.parent().unwrap_or(self.root).to_owned();
        for (list, members) in &self.lists {
            if members.contains(path) {
                return (list.clone(), true);
            }
        }
        if let Some(found) = self.project_of.get(&dir) {
            return found.clone();
        }
        let picked = self
            .ask
            .picked
            .iter()
            .filter_map(|c| match c {
                Choice::Folder(p) if path.starts_with(p) => Some(p),
                _ => None,
            })
            .max_by_key(|p| p.components().count());
        let project = picked.cloned().unwrap_or_else(|| {
            if self.ask.hdl {
                self.root.to_owned()
            } else {
                self.detect(&dir)
            }
        });
        self.project_of.insert(dir, (project.clone(), false));
        (project, false)
    }

    /// The nearest folder with a project file. Makefiles also sit in every
    /// source folder, so they count from the topmost of an unbroken row.
    fn detect(&self, dir: &Path) -> PathBuf {
        let mut weak = None;
        let mut row = false;
        let mut layout = None;
        for at in dir.ancestors().take_while(|d| d.starts_with(self.root)) {
            let listing = self.listing(at);
            let has = |name: &str| listing.names.contains_key(&fold(name));
            let strong = [
                "compile_commands.json",
                "compile_flags.txt",
                ".clangd",
                "configure.ac",
                "platformio.ini",
            ]
            .iter()
            .any(|n| has(n))
                || listing.names.keys().any(|n| {
                    [".sln", ".vcxproj", ".cbp", ".uvprojx", ".ioc"]
                        .iter()
                        .any(|e| n.ends_with(e))
                })
                || ["CMakeLists.txt", "meson.build"].iter().any(|name| {
                    has(name)
                        && read_small(&at.join(name)).is_some_and(|t| {
                            t.lines().any(|l| {
                                l.trim_start()
                                    .get(..7)
                                    .is_some_and(|w| w.eq_ignore_ascii_case("project"))
                            })
                        })
                });
            // A repository can hold many projects: at the workspace folder it
            // only counts when nothing below looks like one.
            let checkout = has(".git") && (at != self.root || weak.is_none() && layout.is_none());
            if strong || checkout {
                return at.to_owned();
            }
            if at != self.root {
                let build = [
                    "Makefile",
                    "makefile",
                    "GNUmakefile",
                    "CMakeLists.txt",
                    "meson.build",
                ]
                .iter()
                .any(|n| has(n));
                if build && (row || weak.is_none()) {
                    weak = Some(at.to_owned());
                }
                row = build;
                if let Some(name) = at.file_name().and_then(|n| n.to_str())
                    && matches!(
                        name.to_ascii_lowercase().as_str(),
                        "src" | "source" | "sources" | "include" | "inc" | "lib" | "test" | "tests"
                    )
                {
                    layout = at.parent().map(Path::to_owned);
                }
            }
        }
        weak.or(layout).unwrap_or_else(|| dir.to_owned())
    }

    fn root_id(&mut self, path: &Path, list: bool) -> u32 {
        if let Some(id) = self.root_ids.get(path) {
            return *id;
        }
        let folder = if list {
            path.parent().unwrap_or(self.root)
        } else {
            path
        };
        // Settings beside the project, else the nearest folder above.
        let mut paths = Vec::new();
        for at in folder.ancestors().take_while(|d| d.starts_with(self.root)) {
            paths = self
                .ask
                .settings
                .iter()
                .filter_map(|name| self.find(at, name))
                .collect();
            if !paths.is_empty() {
                break;
            }
        }
        for path in &paths {
            let Some((stamp, settings)) = self.settings(path) else {
                continue;
            };
            let have = self
                .ask
                .have_settings
                .iter()
                .any(|h| *h == (path.clone(), stamp));
            if !have && !self.answer.settings.iter().any(|(p, ..)| p == path) {
                self.answer
                    .settings
                    .push((path.clone(), stamp, settings.text.clone()));
            }
        }
        let id = self.answer.roots.len() as u32;
        self.answer.roots.push(Root {
            path: path.to_owned(),
            list,
            settings: paths,
        });
        self.root_ids.insert(path.to_owned(), id);
        id
    }

    fn settings(&self, path: &Path) -> Option<(Stamp, Arc<settings::Settings>)> {
        let stamp = Stamp::of(&std::fs::metadata(path).ok()?);
        if let Some((known, settings)) = self.known.lock().unwrap().settings.get(path)
            && *known == stamp
        {
            return Some((stamp, settings.clone()));
        }
        if !projects::allowed_path(self.root, path) {
            return None;
        }
        let read = Arc::new(settings::Settings::read(path)?);
        self.known
            .lock()
            .unwrap()
            .settings
            .insert(path.to_owned(), (stamp, read.clone()));
        Some((stamp, read))
    }

    /// Include folders a project's settings and build files name.
    fn include_dirs(&mut self, project: &Path) -> Vec<PathBuf> {
        let Some(&id) = self.root_ids.get(project) else {
            return Vec::new();
        };
        let root = self.answer.roots[id as usize].clone();
        let folder = if root.list {
            project.parent().unwrap_or(self.root).to_owned()
        } else {
            project.to_owned()
        };
        let mut out: Vec<PathBuf> = Vec::new();
        let mut paths = root.settings;
        for name in ["Makefile", "makefile", "GNUmakefile", "CMakeLists.txt"] {
            if self.has(&folder, name) {
                paths.push(folder.join(name));
            }
        }
        for path in paths {
            let Some((_, settings)) = self.settings(&path) else {
                continue;
            };
            for dir in &settings.include_dirs {
                if let Some(dir) = projects::inside_workspace(self.root, &folder, Path::new(dir))
                    && !out.contains(&dir)
                {
                    out.push(dir);
                }
            }
        }
        out
    }

    // ── Includes ───────────────────────────────────────────────────────

    fn resolve(&mut self, from: &Path, dir: &Path, spelled: &str) -> Option<PathBuf> {
        let key = (dir.to_owned(), spelled.to_owned());
        if let Some(known) = self.resolved.get(&key) {
            return known.clone().filter(|p| p != from);
        }
        let found = self.look_up(from, dir, spelled);
        self.resolved.insert(key, found.clone());
        found.filter(|p| p != from)
    }

    fn look_up(&mut self, from: &Path, dir: &Path, spelled: &str) -> Option<PathBuf> {
        let angled = spelled.starts_with('<');
        let relative = spelled.get(1..)?;
        if relative.is_empty() || Path::new(relative).is_absolute() {
            return None;
        }
        if !angled && let Some(found) = self.find(dir, relative) {
            return Some(found);
        }
        let (project, list) = self.project(from);
        self.root_id(&project, list);
        let dirs = match self.dirs_of.get(&project) {
            Some(dirs) => dirs.clone(),
            None => {
                let dirs = Arc::new(self.include_dirs(&project));
                self.dirs_of.insert(project.clone(), dirs.clone());
                dirs
            }
        };
        for at in dirs.iter() {
            if let Some(found) = self.find(at, relative) {
                return Some(found);
            }
        }
        // Usual layouts: `include/` beside the source folder or above it.
        for at in dir
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(self.root))
            .take(8)
        {
            for sub in ["include", "inc", "src", ""] {
                if let Some(found) = self.find(&at.join(sub), relative) {
                    return Some(found);
                }
            }
        }
        if system_header(relative) {
            return None;
        }
        // Anywhere in the project, nearest first.
        let folder = if list { project.parent()? } else { &project };
        if folder != self.root || self.ask.hdl {
            let names = self.names(folder)?;
            if let Some(found) = names.ending_with(relative, dir) {
                return Some(found);
            }
        }
        self.neighbour(folder, relative)
    }

    /// A header of another project in the same workspace: the public folders
    /// of the projects beside this one, then of those further up. When several
    /// projects have the file, only a shared folder can be the one meant:
    /// every program has its own `config.h`.
    fn neighbour(&self, project: &Path, relative: &str) -> Option<PathBuf> {
        for up in project
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(self.root))
            .take(6)
        {
            let mut only: Option<PathBuf> = None;
            let mut several = false;
            for folder in self.folders(up) {
                let name = folder.file_name()?.to_string_lossy().to_ascii_lowercase();
                let group = matches!(
                    name.as_str(),
                    "lib"
                        | "libs"
                        | "common"
                        | "shared"
                        | "modules"
                        | "components"
                        | "packages"
                        | "third_party"
                        | "thirdparty"
                        | "external"
                        | "extern"
                        | "deps"
                        | "vendor"
                );
                let inner = if group {
                    self.folders(&folder)
                } else {
                    Vec::new()
                };
                for at in std::iter::once(folder).chain(inner) {
                    let found = ["include", "inc", "src", ""]
                        .iter()
                        .find_map(|sub| self.find(&at.join(sub), relative));
                    match found {
                        Some(found) if group => return Some(found),
                        Some(found) => {
                            several |= only.as_ref().is_some_and(|o| *o != found);
                            only = Some(found);
                        }
                        None => {}
                    }
                }
            }
            if several {
                return None;
            }
            if only.is_some() {
                return only;
            }
            if self.cancel.is_cancelled() {
                return None;
            }
        }
        None
    }

    /// The header of a source, or the source of a header.
    fn counterpart(&self, path: &Path) -> Option<PathBuf> {
        let name = path.file_name()?.to_str()?;
        let (stem, _) = name.rsplit_once('.').filter(|(s, _)| !s.is_empty())?;
        let wanted: &[&str] = if super::queue::is_header(&name.to_ascii_lowercase()) {
            &["c", "cpp", "cc", "cxx", "c++", "C"]
        } else {
            &["h", "hpp", "hh", "hxx", "h++", "H"]
        };
        let dir = path.parent()?;
        let mut dirs = vec![dir.to_owned()];
        // The same place below the other half of `include/` and `src/`.
        let halves = ["src", "source", "include", "inc", "lib"];
        for at in dir.ancestors().take_while(|d| *d != self.root).take(8) {
            let Some(up) = at.parent() else { break };
            let half = at
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| halves.contains(&n));
            if at != dir && !half {
                continue;
            }
            let below = dir.strip_prefix(at).ok()?;
            for other in halves {
                if self.has(up, other) {
                    dirs.push(up.join(other).join(below));
                    // `include/<project>/x.h` beside `src/x.c`.
                    dirs.push(
                        up.join(other)
                            .join(below.components().skip(1).collect::<PathBuf>()),
                    );
                    if let Some(project) = up.file_name() {
                        dirs.push(up.join(other).join(project).join(below));
                    }
                }
            }
            if half {
                dirs.push(up.to_owned());
            }
        }
        dirs.iter().find_map(|dir| {
            wanted
                .iter()
                .find_map(|ext| self.find(dir, &format!("{stem}.{ext}")))
        })
    }

    // ── Search ─────────────────────────────────────────────────────────

    /// Every source of the folders and lists the user picked. Hardware
    /// designs are picked to be browsed as a whole.
    fn picked_sources(&mut self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for choice in &self.ask.picked {
            match choice {
                Choice::Folder(dir) => {
                    if let Some(found) =
                        projects::scan_folder(self.root, dir, &self.ask.patterns, self.cancel)
                    {
                        self.answer.limited |= found.limited;
                        out.extend(found.paths);
                    }
                }
                Choice::List(list) => {
                    if let Some(found) =
                        projects::Project::read(self.root, None, list, &self.ask.patterns, true)
                    {
                        self.answer.limited |= found.limited;
                        let listed = found.paths.len();
                        let sources = out.len();
                        out.extend(found.paths.into_iter().filter(|p| p.is_file()));
                        let lost = listed - (out.len() - sources);
                        self.answer.skipped += (found.skipped + lost) as u32;
                    } else {
                        self.answer.unusable = true;
                    }
                }
            }
        }
        out
    }

    /// Source names below a project folder.
    fn names(&self, folder: &Path) -> Option<Names> {
        self.names_of(folder, false)
    }

    /// `generated` lists the sources in folders like `build` and `.bender`
    /// instead, which walks normally leave out.
    fn names_of(&self, folder: &Path, generated: bool) -> Option<Names> {
        let key = (folder.to_owned(), generated);
        if let Some(names) = self.known.lock().unwrap().names.get(&key)
            && names.made.elapsed() < NAMES_AGE
        {
            return Some(names.clone());
        }
        let started = Instant::now();
        let mut paths = Vec::new();
        let mut limited = false;
        let walk = walkdir::WalkDir::new(folder)
            .follow_links(false)
            .max_depth(32)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0
                    || !crate::extension_wasm::should_skip_workspace_entry(e)
                    || generated && generated_sources(e)
            });
        let time = if self.ask.hdl {
            HDL_LISTING_TIME
        } else {
            LISTING_TIME
        };
        for (i, entry) in walk.flatten().enumerate() {
            if i % 512 == 511 {
                if self.cancel.is_cancelled() {
                    return None;
                }
                limited |= started.elapsed() > time;
            }
            if limited || paths.len() >= MAX_NAMES {
                limited = true;
                break;
            }
            if entry.file_type().is_file()
                && crate::lsp::matches_file_patterns(&self.ask.patterns, entry.path())
                && !(generated && projects::walk_includes(folder, entry.path()))
            {
                paths.push(entry.into_path());
            }
        }
        let mut by_name: FxHashMap<String, Vec<u32>> = FxHashMap::default();
        for (i, path) in paths.iter().enumerate() {
            if let Some(name) = path.file_name() {
                by_name
                    .entry(name.to_string_lossy().to_ascii_lowercase())
                    .or_default()
                    .push(i as u32);
            }
        }
        let names = Names {
            made: Instant::now(),
            limited,
            paths: Arc::new(paths),
            by_name: Arc::new(by_name),
        };
        let mut known = self.known.lock().unwrap();
        if known.names.len() >= 32 {
            known.names.clear();
        }
        known.names.insert(key, names.clone());
        Some(names)
    }

    /// Files a name search turns up in the focused file's project and those
    /// its includes lead to, nearest first.
    fn search(&mut self, search: &Search, related: Vec<PathBuf>) -> Vec<PathBuf> {
        let Some(matcher) = Matcher::new(search, self.ask.hdl) else {
            return Vec::new();
        };
        let near = self
            .ask
            .focus
            .as_ref()
            .and_then(|f| f.parent())
            .unwrap_or(self.root)
            .to_owned();
        let own = self
            .answer
            .scope
            .map(|i| self.answer.roots[i as usize].path.clone());
        // Without a file in front, look where the open files are.
        let mut folders: Vec<PathBuf> = own.iter().cloned().chain(related).collect();
        if self.ask.focus.is_none() {
            folders.extend(self.ask.picked.iter().map(|c| c.path().to_owned()));
        }
        let mut files: Vec<PathBuf> = Vec::new();
        let mut done: FxHashSet<PathBuf> = FxHashSet::default();
        for folder in folders {
            if !done.insert(folder.clone()) {
                continue;
            }
            if let Some((_, members)) = self.lists.iter().find(|(list, _)| *list == folder) {
                files.extend(members.iter().cloned());
            } else if let Some(names) = self.names(&folder) {
                self.answer.limited |= names.limited;
                files.extend(names.paths.iter().cloned());
            }
        }
        let mut seen: FxHashSet<PathBuf> = FxHashSet::default();
        files.retain(|p| seen.insert(p.clone()));
        if search.look == Look::Headers {
            files.retain(|p| {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase());
                name.is_some_and(|n| super::queue::is_header(&n))
            });
            files.truncate(MAX_HEADERS);
            return files;
        }
        if self.ask.hdl {
            return self.search_hdl(&matcher, files, &near);
        }
        let limit = match search.look {
            Look::Definitions => MAX_DEFINITIONS,
            Look::Uses | Look::Includes | Look::Headers | Look::Instances => MAX_USES,
            Look::Everywhere => MAX_EVERYWHERE,
            Look::Text => MAX_TEXT,
        };
        let mut found = self.scan(&matcher, files, &near, SEARCH_TIME, limit);
        // Someone asked where this is defined and no related project says:
        // look through the rest of the workspace once, for definitions only.
        if found.is_empty() && search.look == Look::Definitions && self.ask.picked.is_empty() {
            if let Some(names) = self.names(self.root) {
                let rest = names
                    .paths
                    .iter()
                    .filter(|p| !seen.contains(*p))
                    .cloned()
                    .collect();
                found = self.scan(&matcher, rest, &near, WIDE_SEARCH_TIME, limit);
                self.answer.limited |= found.is_empty() && names.limited;
            }
        }
        if matches!(search.look, Look::Everywhere | Look::Includes)
            && self.ask.picked.is_empty()
            && !found.is_empty()
        {
            // The same name in a program with no connection is another thing.
            let anchors: FxHashSet<PathBuf> = if search.look == Look::Includes {
                own.into_iter().collect()
            } else {
                found.iter().map(|p| self.project(p).0).collect()
            };
            if let Some(names) = self.names(self.root) {
                self.answer.limited |= names.limited;
                let mut rest: Vec<PathBuf> = names
                    .paths
                    .iter()
                    .filter(|p| !seen.contains(*p))
                    .cloned()
                    .collect();
                rest.sort_by_cached_key(|p| std::cmp::Reverse(super::queue::affinity(p, &near)));
                let time = Duration::from_millis(self.ask.patience.into());
                let started = Instant::now();
                let mut connected: FxHashMap<PathBuf, (bool, u32)> = FxHashMap::default();
                let mut hits = Vec::new();
                let mut rest = rest.chunks(4096);
                loop {
                    let Some(path) = hits.pop() else {
                        let Some(next) = rest.next() else { break };
                        let left = time.saturating_sub(started.elapsed());
                        if left.is_zero() {
                            self.answer.limited = true;
                            break;
                        }
                        hits = self.scan(&matcher, next.to_vec(), &near, left, usize::MAX);
                        hits.reverse();
                        continue;
                    };
                    let project = self.project(&path).0;
                    let (known, tries) = connected.get(&project).copied().unwrap_or_default();
                    if !known && tries < 8 {
                        let connects = self.connects(&path, &anchors);
                        connected.insert(project, (connects, tries + 1));
                        if !connects {
                            continue;
                        }
                    } else if !known {
                        continue;
                    }
                    if found.len() >= limit {
                        self.answer.limited = true;
                        break;
                    }
                    found.push(path);
                }
            }
        }
        found
    }

    /// Any file of the workspace can define or instantiate a module.
    fn search_hdl(&mut self, matcher: &Matcher, files: Vec<PathBuf>, near: &Path) -> Vec<PathBuf> {
        let limit = match matcher.look {
            Look::Text => MAX_TEXT,
            Look::Definitions => MAX_UNITS,
            _ => MAX_USES,
        };
        let mut missing: FxHashSet<usize> = (0..matcher.words.len()).collect();
        let mut found = self.scan_for(matcher, files, near, SEARCH_TIME, limit, &mut missing);
        // Generated and fetched sources only count when nothing else defines
        // the unit: build folders are full of copies.
        if matcher.look == Look::Definitions && !missing.is_empty() && self.ask.picked.is_empty() {
            // Not the units that were found: their copies would be listed too.
            let rest = Search {
                look: matcher.look,
                words: missing.iter().map(|&i| matcher.words[i].clone()).collect(),
            };
            if let Some(names) = self.names_of(self.root, true)
                && let Some(matcher) = Matcher::new(&rest, true)
            {
                let files = names.paths.to_vec();
                let mut missing = (0..matcher.words.len()).collect();
                let more =
                    self.scan_for(&matcher, files, near, WIDE_SEARCH_TIME, limit, &mut missing);
                found.extend(more);
            }
        }
        found
    }

    /// Whether the include chain of a source leads into one of the projects.
    fn connects(&mut self, start: &Path, projects: &FxHashSet<PathBuf>) -> bool {
        let mut stack = vec![start.to_owned()];
        let mut seen: FxHashSet<PathBuf> = stack.iter().cloned().collect();
        while let Some(path) = stack.pop() {
            if projects.contains(&self.project(&path).0) {
                return true;
            }
            if self.cancel.is_cancelled() || seen.len() > 400 {
                return false;
            }
            let dir = path.parent().unwrap_or(self.root).to_owned();
            for spelled in self.includes_of(&path).iter() {
                if let Some(target) = self.resolve(&path, &dir, spelled)
                    && seen.insert(target.clone())
                {
                    stack.push(target);
                }
            }
        }
        false
    }

    /// Include lines of a source on disk.
    fn includes_of(&mut self, path: &Path) -> Arc<Vec<String>> {
        let Ok(meta) = std::fs::metadata(path) else {
            return Arc::default();
        };
        let stamp = Stamp::of(&meta);
        if let Some(facts) = self.known.lock().unwrap().facts.get(path)
            && facts.stamp == stamp
        {
            return facts.includes.clone();
        }
        let settled = stamp.settled();
        let Some(text) = self.read(path) else {
            return Arc::default();
        };
        let includes = Arc::new(super::queue::include_lines(&text));
        if settled {
            self.known.lock().unwrap().facts.insert(
                path.to_owned(),
                Facts {
                    stamp,
                    includes: includes.clone(),
                },
            );
        }
        includes
    }

    fn scan(
        &mut self,
        matcher: &Matcher,
        files: Vec<PathBuf>,
        near: &Path,
        time: Duration,
        limit: usize,
    ) -> Vec<PathBuf> {
        self.scan_for(matcher, files, near, time, limit, &mut FxHashSet::default())
    }

    /// `missing` holds the hardware units still to find, by word index. A
    /// search for definitions ends when it is empty.
    fn scan_for(
        &mut self,
        matcher: &Matcher,
        mut files: Vec<PathBuf>,
        near: &Path,
        time: Duration,
        limit: usize,
        missing: &mut FxHashSet<usize>,
    ) -> Vec<PathBuf> {
        files.sort_by_cached_key(|p| {
            (
                std::cmp::Reverse(super::queue::affinity(p, near)),
                p.components().count(),
            )
        });
        let started = Instant::now();
        let threads = std::thread::available_parallelism()
            .map_or(2, |n| n.get())
            .clamp(1, 8);
        let mut strong = Vec::new();
        let mut weak = Vec::new();
        for chunk in files.chunks(128 * threads) {
            if self.cancel.is_cancelled() {
                return Vec::new();
            }
            if started.elapsed() > time {
                self.answer.limited = true;
                break;
            }
            let before: Vec<Option<Arc<Words>>> = {
                let known = self.known.lock().unwrap();
                chunk.iter().map(|p| known.words.get(p).cloned()).collect()
            };
            let next = std::sync::atomic::AtomicUsize::new(0);
            type Match = (usize, Hit, Option<Words>, Vec<usize>);
            let mut hits: Vec<Match> = std::thread::scope(|scope| {
                let work = || {
                    let mut hits = Vec::new();
                    let mut buffer = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(path) = chunk.get(i) else {
                            return hits;
                        };
                        if self.cancel.is_cancelled() {
                            return hits;
                        }
                        let mut units = Vec::new();
                        let (hit, words) =
                            matcher.file(path, before[i].as_deref(), &mut buffer, &mut units);
                        if hit != Hit::None || words.is_some() {
                            hits.push((i, hit, words, units));
                        }
                    }
                };
                let spawned: Vec<_> = (1..threads).map(|_| scope.spawn(work)).collect();
                let mut hits = work();
                for thread in spawned {
                    hits.extend(thread.join().unwrap_or_default());
                }
                hits
            });
            hits.sort_unstable_by_key(|h| h.0);
            let mut known = self.known.lock().unwrap();
            for (i, hit, words, units) in hits {
                for unit in units {
                    missing.remove(&unit);
                }
                if let Some(words) = words {
                    known.words.insert(chunk[i].clone(), Arc::new(words));
                }
                match hit {
                    Hit::Strong => strong.push(chunk[i].clone()),
                    Hit::Weak => weak.push(chunk[i].clone()),
                    Hit::None => {}
                }
            }
            drop(known);
            if strong.len() >= limit {
                break;
            }
            // The nearest definitions are the ones asked for.
            if matcher.look == Look::Definitions && !strong.is_empty() && missing.is_empty() {
                break;
            }
        }
        let mut found = if strong.is_empty() { weak } else { strong };
        if found.len() > limit {
            found.truncate(limit);
            self.answer.limited = true;
        }
        found
    }
}

impl Clone for Names {
    fn clone(&self) -> Self {
        Self {
            made: self.made,
            limited: self.limited,
            paths: self.paths.clone(),
            by_name: self.by_name.clone(),
        }
    }
}

impl Names {
    /// The file nearest `dir` whose path ends with `relative`.
    fn ending_with(&self, relative: &str, dir: &Path) -> Option<PathBuf> {
        let suffix = relative.to_ascii_lowercase();
        let name = suffix.rsplit('/').next()?;
        self.by_name
            .get(name)?
            .iter()
            .map(|&i| &self.paths[i as usize])
            .filter(|p| super::queue::ends_with_path(p, &suffix))
            .max_by_key(|p| {
                (
                    super::queue::affinity(p, dir),
                    std::cmp::Reverse(p.components().count()),
                )
            })
            .cloned()
    }
}

/// Folders of generated or fetched hardware sources.
fn generated_sources(entry: &walkdir::DirEntry) -> bool {
    entry.file_type().is_dir()
        && matches!(
            entry.file_name().to_str(),
            Some("build" | "dist" | "target" | ".bender")
        )
}

fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 1 << 20 {
        return None;
    }
    Some(String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned())
}

/// Headers of the compiler and the operating system are not in a workspace:
/// do not search its projects for them.
fn system_header(relative: &str) -> bool {
    let (name, nested) = match relative.split_once('/') {
        Some((first, _)) => (first, true),
        None => (relative, false),
    };
    if nested {
        return matches!(
            name,
            "sys"
                | "bits"
                | "asm"
                | "linux"
                | "net"
                | "netinet"
                | "arpa"
                | "gnu"
                | "machine"
                | "mach"
                | "experimental"
                | "ext"
                | "boost"
                | "gtk"
                | "glib"
                | "openssl"
                | "curl"
                | "Qt"
        );
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        // `<vector>`: no project header lacks a suffix.
        return true;
    };
    ext.eq_ignore_ascii_case("h")
        && matches!(
            stem.to_ascii_lowercase().as_str(),
            "assert"
                | "complex"
                | "ctype"
                | "errno"
                | "fenv"
                | "float"
                | "inttypes"
                | "iso646"
                | "limits"
                | "locale"
                | "math"
                | "setjmp"
                | "signal"
                | "stdalign"
                | "stdarg"
                | "stdatomic"
                | "stdbool"
                | "stddef"
                | "stdint"
                | "stdio"
                | "stdlib"
                | "stdnoreturn"
                | "string"
                | "strings"
                | "tgmath"
                | "threads"
                | "time"
                | "uchar"
                | "wchar"
                | "wctype"
                | "unistd"
                | "fcntl"
                | "pthread"
                | "semaphore"
                | "dirent"
                | "dlfcn"
                | "getopt"
                | "poll"
                | "sched"
                | "syslog"
                | "termios"
                | "netdb"
                | "memory"
                | "malloc"
                | "alloca"
                | "execinfo"
                | "pwd"
                | "grp"
                | "windows"
                | "winsock2"
                | "ws2tcpip"
                | "process"
                | "conio"
                | "io"
                | "direct"
                | "tchar"
                | "intrin"
                | "immintrin"
                | "xmmintrin"
                | "emmintrin"
                | "x86intrin"
        )
}

// ── Matching words in source text ──────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Weak,
    Strong,
}

struct Matcher {
    look: Look,
    hdl: bool,
    /// Lower case words of a hardware search and their indexes.
    units: Option<FxHashMap<Vec<u8>, usize>>,
    words: Vec<String>,
    finders: Vec<memchr::memmem::Finder<'static>>,
    /// Of the words, when only sources with one of them can match.
    hashes: Option<Vec<u64>>,
    text: Option<regex::bytes::Regex>,
}

impl Matcher {
    fn new(search: &Search, hdl: bool) -> Option<Self> {
        let words: Vec<String> = search
            .words
            .iter()
            .filter(|w| !w.is_empty() && w.len() <= 256 && !w.contains(['\n', '\0']))
            .take(if hdl { 512 } else { 16 })
            .map(|w| {
                if hdl {
                    w.to_ascii_lowercase()
                } else {
                    w.clone()
                }
            })
            .collect();
        if words.is_empty() {
            return None;
        }
        let text = if search.look == Look::Text {
            let any: Vec<String> = words.iter().map(|w| regex::escape(w)).collect();
            Some(
                regex::bytes::RegexBuilder::new(&any.join("|"))
                    .case_insensitive(true)
                    .unicode(false)
                    .build()
                    .ok()?,
            )
        } else {
            None
        };
        let plain = |w: &String| {
            w.bytes().all(is_word) && w.bytes().next().is_some_and(|b| !b.is_ascii_digit())
        };
        Some(Self {
            look: search.look,
            hdl,
            units: (hdl && !matches!(search.look, Look::Text | Look::Includes)).then(|| {
                words
                    .iter()
                    .enumerate()
                    .map(|(i, w)| (w.as_bytes().to_vec(), i))
                    .collect()
            }),
            hashes: (search.look != Look::Text && words.iter().all(plain))
                .then(|| words.iter().map(|w| word_hash(w.as_bytes())).collect()),
            finders: words
                .iter()
                .map(|w| memchr::memmem::Finder::new(w).into_owned())
                .collect(),
            words,
            text,
        })
    }

    /// Whether a file matches, and its words if they were not known.
    fn file(
        &self,
        path: &Path,
        before: Option<&Words>,
        buffer: &mut Vec<u8>,
        units: &mut Vec<usize>,
    ) -> (Hit, Option<Words>) {
        use std::io::Read;
        let mut known = false;
        if let Some(words) = before
            && std::fs::metadata(path).is_ok_and(|m| Stamp::of(&m) == words.stamp)
        {
            known = true;
            if let Some(hashes) = &self.hashes
                && !hashes.iter().any(|hash| words.may_have(*hash))
            {
                return (Hit::None, None);
            }
        }
        buffer.clear();
        let Ok(mut file) = std::fs::File::open(path) else {
            return (Hit::None, None);
        };
        let Ok(meta) = file.metadata() else {
            return (Hit::None, None);
        };
        let stamp = Stamp::of(&meta);
        let remember = !known && stamp.settled();
        if !meta.is_file()
            || meta.len() > super::MAX_SOURCE as u64
            || file.read_to_end(buffer).is_err()
        {
            return (Hit::None, None);
        }
        if let Some(wanted) = &self.units {
            // VHDL names have no letter case, and Verilog can use them.
            buffer.make_ascii_lowercase();
            let words = remember.then(|| Words::of(stamp, buffer));
            let hit = hdl::scan(buffer, hdl::is_vhdl(path), self.look, wanted, units);
            return (hit, words);
        }
        // Words of hardware sources are remembered in lower case only.
        let words = (remember && !self.hdl).then(|| Words::of(stamp, buffer));
        (self.bytes(buffer), words)
    }

    fn bytes(&self, text: &[u8]) -> Hit {
        if let Some(regex) = &self.text {
            return if regex.is_match(text) {
                Hit::Strong
            } else {
                Hit::None
            };
        }
        let mut best = Hit::None;
        for (word, finder) in self.words.iter().zip(&self.finders) {
            let mut from = 0;
            while let Some(at) = finder.find(&text[from..]).map(|i| from + i) {
                let end = at + word.len();
                from = end;
                let whole = (at == 0 || !is_word(text[at - 1]) || !is_word(text[at]))
                    && text
                        .get(end)
                        .is_none_or(|b| !is_word(*b) || !is_word(text[end - 1]));
                if !whole {
                    continue;
                }
                let hit = match self.look {
                    Look::Uses
                    | Look::Everywhere
                    | Look::Text
                    | Look::Headers
                    | Look::Instances => Hit::Strong,
                    Look::Includes => includes_at(text, at),
                    Look::Definitions => defines_at(text, at, end),
                };
                match hit {
                    Hit::Strong => return Hit::Strong,
                    Hit::Weak => best = Hit::Weak,
                    Hit::None => {}
                }
            }
        }
        best
    }
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn line_start(text: &[u8], at: usize) -> usize {
    memchr::memrchr(b'\n', &text[..at]).map_or(0, |i| i + 1)
}

fn includes_at(text: &[u8], at: usize) -> Hit {
    let line = text[line_start(text, at)..at].trim_ascii_start();
    if matches!(line.first(), Some(b'#' | b'`')) && line.iter().any(|b| matches!(b, b'"' | b'<')) {
        Hit::Strong
    } else {
        Hit::None
    }
}

fn skip_space(text: &[u8], mut at: usize) -> usize {
    loop {
        while text.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        if text[at.min(text.len())..].starts_with(b"/*") {
            match memchr::memmem::find(&text[at..], b"*/") {
                Some(i) => at += i + 2,
                None => return text.len(),
            }
        } else if text[at.min(text.len())..].starts_with(b"//") {
            match memchr::memchr(b'\n', &text[at..]) {
                Some(i) => at += i + 1,
                None => return text.len(),
            }
        } else {
            return at;
        }
    }
}

/// Whether the word at `at..end` looks like the name being defined. A guess
/// from the text around it: the parser decides once the file is loaded.
fn defines_at(text: &[u8], at: usize, end: usize) -> Hit {
    let start = line_start(text, at);
    let before = &text[start..at];
    let lead = before.trim_ascii_start();
    if let Some(directive) = lead.strip_prefix(b"#") {
        let directive = directive.trim_ascii();
        return if directive == b"define" {
            Hit::Strong
        } else {
            Hit::None
        };
    }
    if lead.starts_with(b"//") || lead.starts_with(b"*") {
        return Hit::None;
    }
    let next = skip_space(text, end);
    let after = text.get(next).copied().unwrap_or(0);
    let previous = {
        let trimmed = before.trim_ascii_end();
        let from = trimmed
            .iter()
            .rposition(|b| !is_word(*b))
            .map_or(0, |i| i + 1);
        &trimmed[from..]
    };
    if matches!(
        previous,
        b"struct" | b"class" | b"union" | b"enum" | b"namespace" | b"concept"
    ) || previous
        .iter()
        .all(|b| b.is_ascii_uppercase() || *b == b'_')
        && !previous.is_empty()
        && [&b"class "[..], b"struct "]
            .iter()
            .any(|k| lead.starts_with(k))
    {
        let opens = after == b'{'
            || after == b':' && text.get(next + 1) != Some(&b':')
            || text[next..].starts_with(b"final")
            || after == b'=';
        return if opens { Hit::Strong } else { Hit::None };
    }
    if previous == b"using" {
        return if after == b'=' {
            Hit::Strong
        } else {
            Hit::None
        };
    }
    if after == b'(' {
        // A call has an operator or an opening bracket before it; a
        // definition has its type, a `*` or nothing.
        let tail = before.trim_ascii_end().last().copied();
        if matches!(
            tail,
            Some(b'=' | b'(' | b',' | b'.' | b'!' | b'+' | b'-' | b'/' | b'?' | b'|' | b'[' | b'{')
        ) || matches!(previous, b"return" | b"else" | b"case" | b"new" | b"goto")
        {
            return Hit::None;
        }
        let mut depth = 0usize;
        let mut close = None;
        for (i, b) in text[next..].iter().take(8000).enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(next + i + 1);
                        break;
                    }
                }
                b';' | b'{' if depth == 0 => break,
                _ => {}
            }
        }
        let Some(mut i) = close else { return Hit::None };
        for _ in 0..6 {
            i = skip_space(text, i);
            match text.get(i) {
                Some(b'{') => return Hit::Strong,
                Some(b':') if text.get(i + 1) != Some(&b':') => return Hit::Strong,
                Some(b'&') => i += 1,
                Some(b'-') if text.get(i + 1) == Some(&b'>') => {
                    // A trailing return type runs up to the body.
                    let rest = &text[i..(i + 300).min(text.len())];
                    return match rest.iter().position(|b| matches!(b, b'{' | b';')) {
                        Some(j) if rest[j] == b'{' => Hit::Strong,
                        _ => Hit::None,
                    };
                }
                _ => {
                    let word = text[i.min(text.len())..]
                        .iter()
                        .take_while(|b| is_word(**b))
                        .count();
                    match &text[i.min(text.len())..i.min(text.len()) + word] {
                        b"const" | b"noexcept" | b"override" | b"final" | b"volatile" => i += word,
                        _ => return Hit::None,
                    }
                }
            }
        }
        return Hit::None;
    }
    // A type name closing its body: `} name_t;`.
    if matches!(after, b';' | b',' | b'[' | b'=') {
        if lead.starts_with(b"typedef") || before.trim_ascii_end().last() == Some(&b'}') {
            return Hit::Strong;
        }
        // A global: its line starts at the margin with a type.
        let margin = before
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
        if margin && !lead.starts_with(b"extern") && !previous.is_empty()
            || margin && before.trim_ascii_end().last() == Some(&b'*')
        {
            return Hit::Strong;
        }
        // `extern` declarations and members are found through includes.
        if lead.starts_with(b"extern") || after == b';' && lead.is_empty() {
            return Hit::None;
        }
    }
    // An enumerator, or an indented declaration.
    if lead.is_empty() && matches!(after, b',' | b'=' | b'}')
        || !lead.is_empty() && !previous.is_empty() && matches!(after, b';' | b'=' | b'[')
    {
        return Hit::Weak;
    }
    Hit::None
}

/// `path` without `.` and `..` parts.
pub(super) fn plain(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            part => out.push(part),
        }
    }
    Some(out)
}
