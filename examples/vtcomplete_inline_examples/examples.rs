//! Training examples of writing with notes, for the neural model.
//!
//! An example is a place in a file being edited, as the editor would show it
//! to the model: definition cards and edit notes, the text below, and the
//! text before the caret, which ends in what was typed next. Notes are made
//! by the editor's own code.
//!
//! Examples come from commits, and from ordinary files that are taken back
//! to a state from which edits lead to them: a name that was renamed, an
//! argument that was added, related lines that were not there yet. In some,
//! notes are missing or come from another file, so that the model learns to
//! follow them only where they fit.
//!
//! `NAME.ex` holds 16-bit numbers. Each example is the lengths of its notes,
//! its text below and its window (one token longer than the model reads, for
//! the last answer), how many of its last tokens count as typed, the
//! language and the kind of example; then the tokens themselves. The upper
//! two bits of a window token say how to learn it: 0 not at all (an edit
//! that the notes give away), 1 as ordinary text, 2 as what was to be
//! written. `NAME.idx` holds the 64-bit start of every example, in numbers.
use super::inline::{
    self,
    notes::{self, Change, Definitions, Note},
    subwords::{Cache, Subwords},
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::{Path, PathBuf};

/// As in the trainer and in the model's file.
const TOTAL: usize = 1280;
const BELOW: usize = 128;
const NOTES: usize = notes::EDIT_TOKENS + notes::DEFINITION_TOKENS;
/// The editor never reads less before the caret when there is more.
const SMALLEST_WINDOW: usize = 256;
/// Most tokens to be written in one example.
const MOST_WRITTEN: usize = 160;
/// Text encoded before the caret, in bytes: more than fits any window.
const BEFORE: usize = 12 * 1024;
const MOST_APPLIED: usize = 12;

const COMMIT: u16 = 0;
const PLAIN: u16 = 1;
const RENAMED: u16 = 2;
const ARGUMENT: u16 = 3;
const RELATED: u16 = 4;
const KINDS: usize = 5;

/// A small random number generator (SplitMix64), so that the same files
/// always give the same examples.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, count: usize) -> usize {
        (self.next() % count.max(1) as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

struct Writer<'s> {
    subwords: &'s Subwords,
    cache: Cache,
    random: Random,
    /// Edit notes of earlier files, to mislead with.
    foreign: Vec<Note>,
    numbers: Vec<u16>,
    starts: Vec<u64>,
    kinds: [usize; KINDS],
    with_edits: usize,
    with_definitions: usize,
}

impl<'s> Writer<'s> {
    fn new(subwords: &'s Subwords, seed: u64) -> Self {
        Self {
            subwords,
            cache: Cache::default(),
            random: Random(seed),
            foreign: Vec::new(),
            numbers: Vec::new(),
            starts: Vec::new(),
            kinds: [0; KINDS],
            with_edits: 0,
            with_definitions: 0,
        }
    }

    /// An example of making one of the changes that turn `old` into `new`,
    /// after some of the others were made. `others` are what other files
    /// define.
    fn add(
        &mut self,
        kind: u16,
        language: u8,
        old: &str,
        found: &[Change],
        others: &[Definitions],
    ) -> bool {
        let random = &mut self.random;
        let targets: Vec<usize> = (0..found.len())
            .filter(|&at| {
                let change = &found[at];
                let blank = |text: &str| -> String { text.split_whitespace().collect() };
                let (before, after) = (blank(&change.old), blank(&change.new));
                after.len() >= 4 && after != before
            })
            .collect();
        if targets.is_empty() {
            return false;
        }
        let target = targets[random.below(targets.len())];
        // Edits are mostly made from top to bottom, sometimes in any order.
        // The latest comes last.
        let mut made: Vec<usize> = if random.chance(70) {
            (0..target).collect()
        } else {
            let mut all: Vec<usize> = (0..found.len()).filter(|&at| at != target).collect();
            for at in (1..all.len()).rev() {
                all.swap(at, random.below(at + 1));
            }
            let keep = random.below(all.len() + 1);
            all.truncate(keep);
            all
        };
        let excess = made.len().saturating_sub(MOST_APPLIED);
        made.drain(..excess);

        // The file at that moment, before and below the change.
        let lines: Vec<&str> = old.split_inclusive('\n').collect();
        let (mut before, mut below) = (String::new(), String::new());
        // Bytes of `before` that the notes give away.
        let mut given = Vec::new();
        let mut line = 0;
        for (index, change) in found.iter().enumerate() {
            let text = if index <= target {
                &mut before
            } else {
                &mut below
            };
            text.extend(lines[line..change.from.start].iter().copied());
            if index != target {
                if made.contains(&index) {
                    if index < target {
                        given.push(text.len()..text.len() + change.new.len());
                    }
                    text.push_str(&change.new);
                } else {
                    text.push_str(&change.old);
                }
            }
            line = change.from.end;
        }
        below.extend(lines[line..].iter().copied());
        if !before.is_empty() && !before.ends_with('\n') {
            return false;
        }
        let change = &found[target];

        // Some changes are begun when reading starts.
        let shared = change
            .old
            .bytes()
            .zip(change.new.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let mut begun = if change.old.is_empty() { 0 } else { shared };
        if change.new.len() > 40 && random.chance(30) {
            begun = begun.max(random.below(change.new.len() / 2));
        }
        while !change.new.is_char_boundary(begun) {
            begun -= 1;
        }

        // The window: the text before, what is written, and the line end
        // after it with the indentation of the line below.
        let mut first = before.len().saturating_sub(BEFORE);
        if first > 0 {
            while !before.is_char_boundary(first) {
                first += 1;
            }
            first += before[first..].find('\n').unwrap_or(0);
        }
        let written_at = before.len() - first;
        let mut text = before[first..].to_owned();
        text.push_str(&change.new);
        let written_end = text.len();
        let mut more = below.len().min(64);
        while !below.is_char_boundary(more) {
            more -= 1;
        }
        text.push_str(&below[..more]);
        let (mut tokens, mut starts) = (Vec::new(), Vec::new());
        if first == 0 {
            tokens.push(self.subwords.document());
            starts.push(0);
        }
        self.subwords
            .encode(&text, &mut self.cache, &mut tokens, &mut starts);
        let end = starts.partition_point(|&start| (start as usize) < written_end);
        // The first token that holds something to be written.
        let aim = starts
            .partition_point(|&start| start as usize <= written_at + begun)
            .saturating_sub(1)
            .max(1);
        if end <= aim {
            return false;
        }
        let end = end.min(aim + MOST_WRITTEN);

        // The text below, as the editor reads it.
        let mut below_tokens = Vec::new();
        if !random.chance(15) {
            let mut most = below.len().min(3072);
            while !below.is_char_boundary(most) {
                most -= 1;
            }
            self.subwords.encode(
                &format!("\n{}", &below[..most]),
                &mut self.cache,
                &mut below_tokens,
                &mut Vec::new(),
            );
            below_tokens.truncate(BELOW);
        }

        // Edit notes.
        let mut edits: Vec<Note> = made
            .iter()
            .rev()
            .filter_map(|&at| notes::note(&found[at].old, &found[at].new))
            .collect();
        let own = edits.clone();
        if !self.foreign.is_empty() {
            let count = 1 + random.below(4);
            let picked: Vec<Note> = (0..count)
                .map(|_| self.foreign[random.below(self.foreign.len())].clone())
                .collect();
            if random.chance(12) {
                edits = picked; // They belong to something else.
            } else if random.chance(25) {
                edits.extend(picked); // Earlier work elsewhere.
            }
        }
        if random.chance(8) {
            edits.clear();
        }
        // Without its notes, an edit is text like any other.
        let given_away = own.iter().any(|note| edits.contains(note));
        self.foreign.extend(own);
        let excess = self.foreign.len().saturating_sub(256);
        self.foreign.drain(..excess);
        let edit_tokens =
            notes::edit_tokens(self.subwords, &mut self.cache, &edits, notes::EDIT_TOKENS);

        // How much is read before the caret varies, as in the editor.
        let room = TOTAL - BELOW - NOTES;
        let room = room + (NOTES + BELOW - edit_tokens.len() - below_tokens.len());
        let random = &mut self.random;
        let most = if random.chance(50) {
            room
        } else {
            SMALLEST_WINDOW + random.below(room - SMALLEST_WINDOW)
        };
        // Definition cards, for what is out of view.
        let window_start = |size: usize| (end + 1).saturating_sub(size + 1);
        let mut definitions = Vec::new();
        if !random.chance(15) {
            let from = first + starts[window_start(most)] as usize;
            let head = Definitions::of(&before);
            let tail = Definitions::of(&below);
            let visible = notes::seen_below(below_tokens.len());
            let mut sources = vec![
                notes::Source {
                    definitions: &head,
                    seen: from..usize::MAX,
                },
                notes::Source {
                    definitions: &tail,
                    seen: 0..visible,
                },
            ];
            sources.extend(others.iter().map(|definitions| notes::Source {
                definitions,
                seen: 0..0,
            }));
            // Chosen from the text before the caret when reading began.
            let known = &text[..written_at + begun];
            definitions = notes::definition_tokens(
                self.subwords,
                &mut self.cache,
                notes::near(known, inline::NEAR),
                &sources,
                notes::DEFINITION_TOKENS,
            );
        }
        let size = most.min(TOTAL - edit_tokens.len() - definitions.len() - below_tokens.len());
        let start = end.saturating_sub(size + 1);
        if start >= aim {
            return false;
        }

        // Write it down.
        self.starts.push(self.numbers.len() as u64);
        self.kinds[kind as usize] += 1;
        self.with_edits += usize::from(!edit_tokens.is_empty());
        self.with_definitions += usize::from(!definitions.is_empty());
        let typed = (end - aim + random.below(24)).min(end - start);
        self.numbers.extend([
            (definitions.len() + edit_tokens.len()) as u16,
            below_tokens.len() as u16,
            (end - start) as u16,
            typed as u16,
            u16::from(language),
            kind,
        ]);
        self.numbers.extend(&definitions);
        self.numbers.extend(&edit_tokens);
        self.numbers.extend(&below_tokens);
        for at in start..end {
            let byte = first + starts[at] as usize;
            let next = first + starts.get(at + 1).map_or(text.len(), |&next| next as usize);
            let learn = if at >= aim {
                2
            } else if given_away
                && given
                    .iter()
                    .any(|range| range.start < next && byte < range.end)
            {
                0
            } else {
                1
            };
            self.numbers.push(tokens[at] | learn << 14);
        }
        true
    }
}

// ------------------------------------------------------- ordinary files

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Where `name` stands in `line` as a whole word.
fn find_word(line: &str, name: &str, from: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut at = from;
    while let Some(found) = line.get(at..)?.find(name) {
        let start = at + found;
        let end = start + name.len();
        if (start == 0 || !word(bytes[start - 1])) && !bytes.get(end).is_some_and(|&b| word(b)) {
            return Some(start);
        }
        at = end;
    }
    None
}

/// The names of a file, with the lines each is on.
fn names(lines: &[&str]) -> FxHashMap<String, Vec<usize>> {
    let mut found: FxHashMap<String, Vec<usize>> = FxHashMap::default();
    for (index, line) in lines.iter().enumerate() {
        for name in line.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
            if name.len() >= 4 && !name.starts_with(|ch: char| ch.is_ascii_digit()) {
                let lines = found.entry(name.to_owned()).or_default();
                if lines.last() != Some(&index) {
                    lines.push(index);
                }
            }
        }
    }
    found
}

/// One of `found`'s names that is on a suitable number of lines. Sorted
/// first, as a hash map has no order to rely on.
fn pick_name<'n>(
    random: &mut Random,
    found: &'n FxHashMap<String, Vec<usize>>,
    count: std::ops::RangeInclusive<usize>,
) -> Option<(&'n str, &'n [usize])> {
    let mut usable: Vec<(&str, &[usize])> = found
        .iter()
        .filter(|(_, lines)| count.contains(&lines.len()))
        .map(|(name, lines)| (name.as_str(), &lines[..]))
        .collect();
    usable.sort_unstable();
    (!usable.is_empty()).then(|| usable[random.below(usable.len())])
}

/// Whether `name` is made of several words, as in `user_name` or `userName`.
/// Then it is a name someone chose: in no language a keyword, and not an
/// ordinary word of prose.
fn chosen(name: &str) -> bool {
    let name = name.trim_matches('_');
    let bytes = name.as_bytes();
    name.contains('_')
        || bytes
            .windows(2)
            .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
}

/// What `name` might have been called before: one of its words is another
/// of the file's words, or missing.
fn earlier_name(
    random: &mut Random,
    name: &str,
    found: &FxHashMap<String, Vec<usize>>,
) -> Option<String> {
    let parts = |name: &str| -> Vec<String> {
        let mut parts: Vec<String> = vec![String::new()];
        let mut last = '_';
        for ch in name.chars() {
            if (ch == '_') != (last == '_') || (ch.is_uppercase() && last.is_lowercase()) {
                parts.push(String::new());
            }
            parts.last_mut().unwrap().push(ch);
            last = ch;
        }
        parts.retain(|part| !part.is_empty());
        parts
    };
    let mut own = parts(name);
    let words: Vec<usize> = (0..own.len())
        .filter(|&at| !own[at].starts_with('_'))
        .collect();
    let at = words[random.below(words.len())];
    if words.len() > 1 && random.chance(30) {
        // `user_name` was `name`, and `userName` was `user`.
        own.remove(at);
        if own.get(at).is_some_and(|part| part.starts_with('_')) {
            own.remove(at);
        } else if own.len() == at && own.last().is_some_and(|part| part.starts_with('_')) {
            own.pop();
        }
    } else {
        let (donor, _) = pick_name(random, found, 1..=usize::MAX)?;
        let given = parts(donor);
        let given = given
            .iter()
            .find(|part| part.len() >= 3 && !part.starts_with('_'))?;
        own[at] = if own[at].starts_with(|ch: char| ch.is_uppercase()) {
            let mut chars = given.chars();
            chars.next()?.to_uppercase().chain(chars).collect()
        } else {
            given.to_lowercase()
        };
    }
    let made = own.concat();
    let usable = made.len() >= 2
        && made != name
        && !found.contains_key(&made)
        && !made.starts_with(|ch: char| ch.is_ascii_digit());
    usable.then_some(made)
}

/// `line` with the last argument of its call of `name` taken away.
fn without_argument(line: &str, name: &str) -> Option<String> {
    let at = find_word(line, name, 0)? + name.len();
    let open = at + usize::from(line[at..].starts_with('('));
    if open == at {
        return None;
    }
    let (mut depth, mut comma) = (0i32, None);
    let mut quote = None;
    for (index, byte) in line.bytes().enumerate().skip(open) {
        match (quote, byte) {
            (Some(open), _) if open == byte => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'' | b'`') => quote = Some(byte),
            (None, b'(' | b'[' | b'{') => depth += 1,
            (None, b')') if depth == 0 => {
                let comma = comma?;
                return Some(format!("{}{}", &line[..comma], &line[index..]));
            }
            (None, b')' | b']' | b'}') => depth -= 1,
            (None, b',') if depth == 0 => comma = Some(index),
            _ => {}
        }
    }
    None
}

/// `text` as it might have been before someone edited it into what it is.
fn earlier(random: &mut Random, kind: u16, text: &str) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if lines.len() < 8 {
        return None;
    }
    if kind == PLAIN {
        // Some lines are not there yet.
        let count = 1 + random.below(6);
        let from = random.below(lines.len() - count);
        return Some([lines[..from].concat(), lines[from + count..].concat()].concat());
    }
    let found = names(&lines);
    let mut names = found.clone();
    names.retain(|name, _| chosen(name));
    let mut old: Vec<String> = lines.iter().map(|&line| line.to_owned()).collect();
    match kind {
        RENAMED => {
            let (name, places) = pick_name(random, &names, 3..=40)?;
            let before = earlier_name(random, name, &found)?;
            for &at in places {
                let mut line = String::new();
                let mut rest = 0;
                while let Some(start) = find_word(lines[at], name, rest) {
                    line.push_str(&lines[at][rest..start]);
                    line.push_str(&before);
                    rest = start + name.len();
                }
                line.push_str(&lines[at][rest..]);
                old[at] = line;
            }
        }
        ARGUMENT => {
            // Only names that are called with several arguments.
            let mut called: FxHashMap<String, Vec<usize>> = FxHashMap::default();
            for (name, places) in &found {
                let calls: Vec<usize> = places
                    .iter()
                    .copied()
                    .filter(|&at| without_argument(lines[at], name).is_some())
                    .collect();
                called.insert(name.clone(), calls);
            }
            let (name, places) = pick_name(random, &called, 2..=30)?;
            for &at in places {
                old[at] = without_argument(lines[at], name)?;
            }
        }
        _ => {
            // Every line about something is not there yet.
            let (_, places) = pick_name(random, &names, 2..=8)?;
            for &at in places {
                old[at].clear();
            }
        }
    }
    Some(old.concat())
}

fn add_file(
    writer: &mut Writer<'_>,
    language: u8,
    text: &str,
    others: &[Definitions],
    count: usize,
) {
    for _ in 0..count {
        let kind = match writer.random.below(100) {
            0..40 => PLAIN,
            40..60 => RENAMED,
            60..80 => ARGUMENT,
            _ => RELATED,
        };
        let Some(old) = earlier(&mut writer.random, kind, text) else {
            continue;
        };
        if let Some(found) = notes::changes(&old, text) {
            writer.add(kind, language, &old, &found, others);
        }
    }
}

// ----------------------------------------------------------------- files

fn save(directory: &Path, name: &str, parts: Vec<Writer<'_>>) {
    use std::io::Write;
    let create = |ending: &str| {
        let path = directory.join(format!("{name}.{ending}"));
        std::io::BufWriter::new(std::fs::File::create(path).unwrap())
    };
    let (mut numbers, mut index) = (create("ex"), create("idx"));
    let (mut offset, mut examples, mut edits, mut definitions) = (0u64, 0, 0, 0);
    let mut kinds = [0; KINDS];
    for part in parts {
        for number in &part.numbers {
            numbers.write_all(&number.to_le_bytes()).unwrap();
        }
        for start in &part.starts {
            index.write_all(&(offset + start).to_le_bytes()).unwrap();
        }
        offset += part.numbers.len() as u64;
        examples += part.starts.len();
        edits += part.with_edits;
        definitions += part.with_definitions;
        for (total, count) in kinds.iter_mut().zip(part.kinds) {
            *total += count;
        }
    }
    numbers.flush().unwrap();
    index.flush().unwrap();
    println!(
        "{name}: {examples} examples, {:.0} numbers each, {edits} with edits, {definitions} with definitions; \
         {} commits, {} plain, {} renamed, {} arguments, {} related",
        offset as f64 / examples.max(1) as f64,
        kinds[0],
        kinds[1],
        kinds[2],
        kinds[3],
        kinds[4],
    );
}

const THREADS: usize = 12;

/// Run `work` over `items` on several threads, each with its own writer.
fn spread<'s, T: Sync>(
    subwords: &'s Subwords,
    items: &[T],
    work: impl Fn(&mut Writer<'s>, &[T]) + Sync,
) -> Vec<Writer<'s>> {
    let share = items.len().div_ceil(THREADS).max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(share)
            .enumerate()
            .map(|(index, part)| {
                let work = &work;
                scope.spawn(move || {
                    let mut writer = Writer::new(subwords, 1 + index as u64);
                    work(&mut writer, part);
                    writer
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect()
    })
}

/// Examples from commits, as `filter_vtcomplete_inline_commits.py` wrote
/// them. Languages the model is never trained on are left out.
pub(crate) fn export_commits(directory: &Path, name: &str, commits: &Path, subwords: &Subwords) {
    let text = std::fs::read_to_string(commits).expect("commits file");
    let lines: Vec<&str> = text.lines().collect();
    let parts = spread(subwords, &lines, |writer, lines| {
        for line in lines {
            let commit: serde_json::Value = serde_json::from_str(line).expect("a commit");
            let field = |name: &str| commit[name].as_str().unwrap_or_default();
            let language = super::language(Path::new(field("file")));
            if language.is_empty() {
                continue;
            }
            let (old, new) = (field("old"), field("new"));
            let Some(found) = notes::changes(old, new) else {
                continue;
            };
            let id = inline::language_id(language);
            // A commit of several changes has several to offer.
            for _ in 0..found.len().min(3) {
                writer.add(COMMIT, id, old, &found, &[]);
            }
        }
    });
    save(directory, name, parts);
}

/// Examples from ordinary files. Whole folders are taken, so that a file's
/// neighbours can be the other files open with it, until there are `most`
/// files. Files in `skip` are left out, or with `only` they are the ones
/// examples are made of.
pub(crate) fn export_files(
    directory: &Path,
    name: &str,
    files: &[PathBuf],
    listed: &FxHashSet<String>,
    only: bool,
    most: usize,
    subwords: &Subwords,
) {
    const EACH: usize = 7;
    let mut folders: FxHashMap<&Path, Vec<&PathBuf>> = FxHashMap::default();
    for path in files {
        if !super::language(path).is_empty() {
            let folder = path.parent().unwrap_or(Path::new(""));
            folders.entry(folder).or_default().push(path);
        }
    }
    let is_listed = |path: &Path| listed.contains(&super::slashed(&path.to_string_lossy()));
    let mut folders: Vec<Vec<&PathBuf>> = folders.into_values().collect();
    folders.sort_unstable_by_key(|files| super::hash(&files[0].to_string_lossy()));
    let mut taken = 0;
    let mut met: FxHashMap<&str, usize> = FxHashMap::default();
    let chosen: Vec<Vec<&PathBuf>> = folders
        .into_iter()
        .filter_map(|mut files| {
            if taken >= most {
                return None;
            }
            files.sort_unstable();
            // A large folder is of one kind, and so are many small ones.
            files.truncate(24);
            let language = super::language(files[0]);
            let count = met.entry(language).or_default();
            let usable = files.iter().filter(|path| is_listed(path) == only).count();
            if usable == 0 || *count > most / 12 {
                return None;
            }
            *count += usable;
            taken += usable;
            Some(files)
        })
        .collect();
    println!("{name}: {} folders, {taken} files", chosen.len());
    let parts = spread(subwords, &chosen, |writer, folders| {
        for files in folders {
            let texts: Vec<(&PathBuf, String)> = files
                .iter()
                .filter_map(|path| {
                    if std::fs::metadata(path).ok()?.len() > 200_000 {
                        return None;
                    }
                    let text = std::fs::read_to_string(path).ok()?.replace("\r\n", "\n");
                    let longest = text.lines().map(str::len).max().unwrap_or(0);
                    (longest <= 500).then_some((*path, text))
                })
                .collect();
            for (index, (path, text)) in texts.iter().enumerate() {
                if is_listed(path) != only {
                    continue;
                }
                // Files kept apart are never shown as neighbours either.
                let others: Vec<Definitions> = texts
                    .iter()
                    .enumerate()
                    .filter(|&(at, (other, _))| {
                        at != index && at.abs_diff(index) <= 2 && (only || !is_listed(other))
                    })
                    .map(|(_, (_, text))| Definitions::of(text))
                    .collect();
                let id = inline::language_id(super::language(path));
                add_file(writer, id, text, &others, EACH);
            }
        }
    });
    save(directory, name, parts);
}

/// Print some examples to read through.
pub(crate) fn show(path: &Path, count: usize, subwords: &Subwords) {
    let numbers: Vec<u16> = std::fs::read(path)
        .expect("examples")
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let starts: Vec<usize> = std::fs::read(path.with_extension("idx"))
        .expect("index")
        .as_chunks::<8>()
        .0
        .iter()
        .map(|start| u64::from_le_bytes(*start) as usize)
        .collect();
    let spell = |tokens: &[u16]| -> String {
        let mut bytes = Vec::new();
        for &token in tokens {
            match token & 0x3fff {
                notes::DEFINITION => bytes.extend("\n[definition] ".bytes()),
                notes::EDIT => bytes.extend("\n[edit] ".bytes()),
                notes::BECOMES => bytes.extend(" [becomes] ".bytes()),
                token => bytes.extend(subwords.bytes(token)),
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    };
    for index in 0..count.min(starts.len()) {
        let at = starts[index * starts.len() / count.max(1)];
        let [notes, below, window, typed, language, kind] = numbers[at..at + 6] else {
            unreachable!()
        };
        let mut rest = &numbers[at + 6..];
        let mut part = |length: u16| {
            let (head, tail) = rest.split_at(length as usize);
            rest = tail;
            head
        };
        let (notes, below, window) = (part(notes), part(below), part(window));
        let aim = window
            .iter()
            .position(|token| token >> 14 == 2)
            .unwrap_or(window.len());
        let given = window.iter().filter(|&&token| token >> 14 == 0).count();
        println!(
            "\n======== kind {kind}, language {language}, {} + {} + {} tokens, {typed} typed, {given} given away",
            notes.len(),
            below.len(),
            window.len(),
        );
        println!("---- notes{}", spell(notes));
        println!(
            "---- before\n{}",
            spell(&window[aim.saturating_sub(60)..aim])
        );
        println!("---- written\n{}", spell(&window[aim..]));
        println!("---- below{}", spell(&below[..below.len().min(30)]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_chosen_names_are_renamed() {
        for name in [
            "user_name",
            "userName",
            "UserName",
            "_user_name",
            "MAX_SIZE",
        ] {
            assert!(chosen(name), "{name}");
        }
        for name in [
            "import",
            "return",
            "Public",
            "SELECT",
            "__future__",
            "None",
            "else",
        ] {
            assert!(!chosen(name), "{name}");
        }
        let text = "from typing import Any\n".repeat(5) + &"user_name = load(Any)\n".repeat(5);
        for seed in 0..200 {
            let mut random = Random(seed);
            if let Some(old) = earlier(&mut random, RENAMED, &text) {
                assert_eq!(old.matches("from typing import Any").count(), 5, "{old}");
                assert_eq!(old.matches("user_name").count(), 0);
            }
        }
    }

    #[test]
    fn the_last_argument_is_taken_away() {
        let without = |line: &str| without_argument(line, "run");
        assert_eq!(without("x = run(a, b);").as_deref(), Some("x = run(a);"));
        assert_eq!(
            without("run(f(a, b), \"x, y)\") + 1").as_deref(),
            Some("run(f(a, b)) + 1")
        );
        for line in ["run(a)", "run()", "rerun(a, b)", "run(a, b", "run[a, b]"] {
            assert_eq!(without(line), None, "{line}");
        }
    }
}
