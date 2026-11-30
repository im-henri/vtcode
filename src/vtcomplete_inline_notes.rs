//! Notes the language model reads before its window: what the names near the
//! caret mean, and what was changed lately.
//!
//! The editor and the export of training data both build notes with this
//! code, so that the model is used the way it was taught. Nothing here knows
//! a particular language: a change is a change in any text, and definitions
//! are found by the few shapes most languages share. Text without any gets
//! no cards, and the model uses the room for more of the text instead.
//!
//! Notes are tokens. Three bytes that text does not use mark their parts:
//!
//! - a definition card: `DEFINITION`, then a signature and perhaps members;
//! - an edit note: `EDIT`, the old text, `BECOMES`, the new text.
use rustc_hash::{FxHashMap, FxHashSet};
use std::ops::Range;

use super::subwords::{Cache, Subwords};

pub(crate) const DEFINITION: u16 = 1;
pub(crate) const EDIT: u16 = 2;
pub(crate) const BECOMES: u16 = 3;

/// Most tokens of all edit notes, and of all definition cards.
pub(crate) const EDIT_TOKENS: usize = 256;
pub(crate) const DEFINITION_TOKENS: usize = 128;
/// Most tokens of one side of an edit note, and of one card.
const SIDE_TOKENS: usize = 40;
const CARD_TOKENS: usize = 48;
/// Unchanged text shown on each side of a change, in bytes.
const CONTEXT: usize = 24;
/// A change of more lines than this was not typed: the file was replaced.
const MAX_CHANGED_LINES: usize = 200;
/// Larger texts are not watched for changes.
const MAX_WATCHED: usize = 512 * 1024;
const MAX_DOCUMENTS: usize = 8;
const MAX_EVENTS: usize = 64;
/// Edits this many lines apart belong together.
const NEAR_LINES: usize = 2;

fn word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

// ---------------------------------------------------------------- changes

/// Lines of one text replaced by lines of another.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Change {
    /// Where in the old text, and where in the new one, in lines.
    pub(crate) from: Range<usize>,
    pub(crate) to: Range<usize>,
    pub(crate) old: String,
    pub(crate) new: String,
}

/// How many bytes of whole lines two texts share at their start, and then
/// at their end. Only bytes are compared, so that a letter typed in a large
/// file costs little.
fn shared_lines(old: &str, new: &str) -> (usize, usize) {
    const STEP: usize = 256;
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let mut head = 0;
    while let (Some(x), Some(y)) = (a.get(head..head + STEP), b.get(head..head + STEP))
        && x == y
    {
        head += STEP;
    }
    head += a[head..]
        .iter()
        .zip(&b[head..])
        .take_while(|(x, y)| x == y)
        .count();
    if head < a.len() || head < b.len() {
        head = a[..head]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |at| at + 1);
    }
    let (a, b) = (&a[head..], &b[head..]);
    let shortest = a.len().min(b.len());
    let mut tail = 0;
    while tail + STEP <= shortest
        && a[a.len() - tail - STEP..a.len() - tail] == b[b.len() - tail - STEP..b.len() - tail]
    {
        tail += STEP;
    }
    tail += a[..a.len() - tail]
        .iter()
        .rev()
        .zip(b[..b.len() - tail].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    // The shared end starts with a whole line in both texts.
    let starts = |text: &[u8]| tail == text.len() || text[text.len() - tail - 1] == b'\n';
    if !starts(a) || !starts(b) {
        let end = &a[a.len() - tail..];
        tail = end
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(0, |at| end.len() - at - 1);
    }
    (head, tail)
}

/// How many lines `text` has.
fn line_count(text: &str) -> usize {
    let ends = text.bytes().filter(|&byte| byte == b'\n').count();
    ends + usize::from(!text.is_empty() && !text.ends_with('\n'))
}

/// The share of the longer line that two lines have in common at their ends.
fn likeness(a: &str, b: &str) -> f32 {
    let (a, b) = (a.trim(), b.trim());
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.;
    }
    let (head, tail) = common_ends(a, b);
    (head + tail) as f32 / longest as f32
}

/// The changes that turn `old` into `new`, from top to bottom. None when
/// so much changed that nobody typed it.
pub(crate) fn changes(old: &str, new: &str) -> Option<Vec<Change>> {
    let (head, tail) = shared_lines(old, new);
    let (a, b): (Vec<&str>, Vec<&str>) = (
        old[head..old.len() - tail].split_inclusive('\n').collect(),
        new[head..new.len() - tail].split_inclusive('\n').collect(),
    );
    let mut found = Vec::new();
    if a.is_empty() && b.is_empty() {
        return Some(found);
    }
    // Changes far apart leave a long stretch between them to compare.
    if a.len().max(b.len()) > 20_000 {
        return None;
    }
    let above = line_count(&old[..head]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    // Lines that stay. What lies between them changed: the parts the
    // comparison itself reports as deleted and inserted may overlap.
    let mut kept = vec![(0, 0, 0)];
    kept.extend(
        similar::capture_diff_slices_deadline(similar::Algorithm::Patience, &a, &b, Some(deadline))
            .iter()
            .filter(|op| op.tag() == similar::DiffTag::Equal)
            .map(|op| {
                (
                    op.old_range().start,
                    op.new_range().start,
                    op.old_range().len(),
                )
            }),
    );
    kept.push((a.len(), b.len(), 0));
    let mut changed = 0;
    for pair in kept.windows(2) {
        let [(a_at, b_at, length), (a_next, b_next, _)] = pair else {
            continue;
        };
        let (from, to) = (a_at + length..*a_next, b_at + length..*b_next);
        if from.is_empty() && to.is_empty() {
            continue;
        }
        changed += from.len().max(to.len());
        if changed > MAX_CHANGED_LINES {
            return None;
        }
        // Lines that were each changed a little are changes of their own.
        let paired = from.len() == to.len()
            && from.len() > 1
            && from
                .clone()
                .zip(to.clone())
                .all(|(x, y)| likeness(a[x], b[y]) >= 0.5);
        let parts: Vec<(Range<usize>, Range<usize>)> = if paired {
            from.zip(to).map(|(x, y)| (x..x + 1, y..y + 1)).collect()
        } else {
            vec![(from, to)]
        };
        for (from, to) in parts {
            found.push(Change {
                old: a[from.clone()].concat(),
                new: b[to.clone()].concat(),
                from: from.start + above..from.end + above,
                to: to.start + above..to.end + above,
            });
        }
    }
    Some(found)
}

/// How many bytes two texts share at their start and then at their end,
/// both at character boundaries.
fn common_ends(a: &str, b: &str) -> (usize, usize) {
    let head: usize = a
        .chars()
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum();
    let tail: usize = a[head..]
        .chars()
        .rev()
        .zip(b[head..].chars().rev())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len_utf8())
        .sum();
    (head, tail)
}

/// A change made short: what differs and a few words around it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Note {
    pub(crate) old: String,
    pub(crate) new: String,
    /// Only what differs: equal in changes that do the same elsewhere.
    core: (String, String),
}

/// The note for replacing `old` with `new`, unless only blanks differ.
pub(crate) fn note(old: &str, new: &str) -> Option<Note> {
    let blank = |text: &str| -> String { text.split_whitespace().collect() };
    if blank(old) == blank(new) {
        return None;
    }
    let (mut head, mut tail) = common_ends(old, new);
    // Whole words differ, not parts of them.
    let inside = |text: &str, at: usize| {
        text[..at].chars().next_back().is_some_and(word)
            && text[at..].chars().next().is_some_and(word)
    };
    while inside(old, head) || inside(new, head) {
        head -= old[..head].chars().next_back().map_or(1, char::len_utf8);
    }
    while inside(old, old.len() - tail) || inside(new, new.len() - tail) {
        let at = old.len() - tail;
        tail -= old[at..].chars().next().map_or(1, char::len_utf8);
    }
    let core = (
        old[head..old.len() - tail].trim().to_owned(),
        new[head..new.len() - tail].trim().to_owned(),
    );
    // A few words around it, on the same line.
    let line = old[..head].rfind('\n').map_or(0, |at| at + 1);
    let mut start = head;
    for (at, _) in old[line..head].char_indices().rev() {
        if head - (line + at) > CONTEXT {
            break;
        }
        start = line + at;
    }
    while inside(old, start) && start < head {
        start += old[start..].chars().next().map_or(1, char::len_utf8);
    }
    let after = &old[old.len() - tail..];
    let line_end = after.find('\n').unwrap_or(after.len());
    let mut more = after[..line_end]
        .char_indices()
        .map(|(at, ch)| at + ch.len_utf8())
        .take_while(|&end| end <= CONTEXT)
        .last()
        .unwrap_or(0);
    while more > 0 && inside(after, more) {
        more -= after[..more].chars().next_back().map_or(1, char::len_utf8);
    }
    let side = |text: &str| -> String {
        text[start..text.len() - tail + more]
            .trim()
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    };
    Some(Note {
        old: side(old),
        new: side(new),
        core,
    })
}

/// Encode `text` for a note: at most `most` tokens, none of them a mark.
fn encode(subwords: &Subwords, cache: &mut Cache, text: &str, most: usize) -> Vec<u16> {
    let mut tokens = Vec::new();
    // No token is longer than a few dozen bytes, so this much is plenty.
    let mut end = text.len().min(most * 64);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    subwords.encode(&text[..end], cache, &mut tokens, &mut Vec::new());
    tokens.retain(|&token| !(DEFINITION..=BECOMES).contains(&token));
    tokens.truncate(most);
    tokens
}

/// The latest of `notes`, which come latest first, as tokens: the latest
/// one ends up last, next to the text. Changes that do the same are noted
/// once.
pub(crate) fn edit_tokens<'n>(
    subwords: &Subwords,
    cache: &mut Cache,
    notes: impl IntoIterator<Item = &'n Note>,
    most: usize,
) -> Vec<u16> {
    let mut seen: FxHashSet<&(String, String)> = FxHashSet::default();
    let mut parts: Vec<Vec<u16>> = Vec::new();
    let mut left = most;
    for note in notes {
        if left < 8 {
            break;
        }
        if !seen.insert(&note.core) {
            continue;
        }
        let mut part = vec![EDIT];
        part.extend(encode(subwords, cache, &note.old, SIDE_TOKENS));
        part.push(BECOMES);
        part.extend(encode(subwords, cache, &note.new, SIDE_TOKENS));
        if part.len() <= left {
            left -= part.len();
            parts.push(part);
        }
    }
    parts.into_iter().rev().flatten().collect()
}

/// Which tokens of the notes may be recalled when one like them comes up:
/// for each token, whether the one after it follows as text that still
/// stands. The old side of an edit note is gone, and marks are not text.
pub(crate) fn recallable(notes: &[u16]) -> Vec<bool> {
    let mut old = false;
    notes
        .iter()
        .enumerate()
        .map(|(at, &token)| {
            match token {
                EDIT => old = true,
                BECOMES | DEFINITION => old = false,
                _ => {}
            }
            let mark = |token: u16| (DEFINITION..=BECOMES).contains(&token);
            !old && !mark(token) && notes.get(at + 1).is_some_and(|&next| !mark(next))
        })
        .collect()
}

// ---------------------------------------------------------------- history

struct Watched {
    key: u64,
    /// The text when the edits now being made began, and the latest.
    base: String,
    seen: String,
    /// Where those edits are, in lines of `seen`.
    region: Option<Range<usize>>,
}

impl Watched {
    /// What was changed since the latest edits began.
    fn changes(&self) -> Vec<Change> {
        if self.region.is_none() {
            return Vec::new();
        }
        changes(&self.base, &self.seen).unwrap_or_default()
    }
}

/// What was changed lately, in any document, kept in memory only. It learns
/// of changes by comparing each text with the one before, so it needs no
/// help from whatever made them.
#[derive(Default)]
pub(crate) struct History {
    /// The document edited last comes last.
    documents: Vec<Watched>,
    /// Edits that are done, the latest last.
    events: Vec<Note>,
    /// The active document and its caret line.
    caret: (u64, usize),
    /// Changes whenever the notes may have changed.
    pub(crate) version: u64,
}

impl History {
    /// Look at the text of document `key`, where the caret is on line
    /// `caret`. Only text that the user really has may be shown here.
    pub(crate) fn observe(&mut self, key: u64, text: &str, caret: usize) {
        if self.caret != (key, caret) {
            self.version += 1;
            self.caret = (key, caret);
        }
        let index = self.documents.iter().position(|one| one.key == key);
        if text.len() > MAX_WATCHED {
            if let Some(index) = index {
                self.documents.remove(index);
            }
            return;
        }
        let Some(index) = index else {
            self.settle();
            if self.documents.len() >= MAX_DOCUMENTS {
                self.documents.remove(0);
            }
            self.documents.push(Watched {
                key,
                base: text.to_owned(),
                seen: text.to_owned(),
                region: None,
            });
            return;
        };
        if self.documents[index].seen == text {
            return;
        }
        self.version += 1;
        if index + 1 < self.documents.len() {
            // Work moved on to another document.
            self.settle();
            let document = self.documents.remove(index);
            self.documents.push(document);
        }
        let document = self.documents.last_mut().unwrap();
        // Where the text differs from the one before, in lines.
        let (head, tail) = shared_lines(&document.seen, text);
        let start = line_count(&text[..head]);
        let from = start..start + line_count(&document.seen[head..document.seen.len() - tail]);
        let to = start..start + line_count(&text[head..text.len() - tail]);
        let near = document.region.as_ref().is_none_or(|region| {
            from.start <= region.end + NEAR_LINES && region.start <= from.end + NEAR_LINES
        });
        if !near {
            self.settle();
        }
        let document = self.documents.last_mut().unwrap();
        // The lines of the earlier edits move along with the new one.
        let moved = |line: usize| {
            if line >= from.end {
                line - from.end + to.end
            } else {
                line.min(to.end)
            }
        };
        let region = match document.region.take() {
            Some(region) => region.start.min(to.start)..moved(region.end).max(to.end),
            None => to.clone(),
        };
        document.region = Some(region);
        document.seen.clear();
        document.seen.push_str(text);
        // Only a large step can come from outside.
        if from.len().max(to.len()) > MAX_CHANGED_LINES
            && changes(&document.base, &document.seen).is_none()
        {
            // Replaced from outside: a new start, not an edit.
            document.base.clone_from(&document.seen);
            document.region = None;
        }
    }

    /// The edits being made in the latest document are done.
    fn settle(&mut self) {
        let Some(document) = self.documents.last_mut() else {
            return;
        };
        let done = document.changes();
        document.region = None;
        document.base.clone_from(&document.seen);
        for change in done {
            let Some(mut note) = note(&change.old, &change.new) else {
                continue;
            };
            // A change of a change is one change.
            if let Some(at) = self
                .events
                .iter()
                .position(|event| !note.old.is_empty() && event.new == note.old)
            {
                let before = self.events.remove(at);
                if before.old == note.new {
                    continue; // Changed back.
                }
                note.core.0 = before.core.0;
                note.old = before.old;
            }
            self.events.push(note);
        }
        let excess = self.events.len().saturating_sub(MAX_EVENTS);
        self.events.drain(..excess);
    }

    /// Notes on what was changed, the latest first. What is being typed at
    /// the caret is left out: the model sees it as text.
    pub(crate) fn notes(&self) -> Vec<Note> {
        let (key, caret) = self.caret;
        let mut notes: Vec<Note> = Vec::new();
        if let Some(document) = self.documents.last() {
            notes.extend(
                document
                    .changes()
                    .iter()
                    .filter(|change| {
                        document.key != key || caret < change.to.start || caret > change.to.end
                    })
                    .filter_map(|change| note(&change.old, &change.new)),
            );
        }
        notes.reverse();
        notes.extend(self.events.iter().rev().cloned());
        notes
    }
}

// ------------------------------------------------------------ definitions

/// Words after which a name is being defined. Those of `TYPES` have
/// members worth showing.
const TYPES: &[&str] = &[
    "class",
    "struct",
    "enum",
    "interface",
    "trait",
    "type",
    "union",
    "record",
    "protocol",
    "object",
    "message",
    "contract",
    "newtype",
    "actor",
    "TABLE",
    "table",
];
const FUNCTIONS: &[&str] = &[
    "fn",
    "func",
    "function",
    "def",
    "fun",
    "sub",
    "proc",
    "procedure",
    "macro_rules",
    "defmacro",
    "defp",
    "define",
    "FUNCTION",
    "PROCEDURE",
];
/// Words that start a statement, so that a name with arguments after them
/// is used, not defined.
const STATEMENTS: &[&str] = &[
    "if", "for", "while", "switch", "catch", "return", "else", "do", "new", "throw", "using",
    "lock", "foreach", "when", "until", "unless", "elif", "elsif", "await", "yield", "assert",
    "match", "case", "with", "not", "and", "or", "in", "delete", "typeof", "sizeof", "echo",
    "print", "import", "from", "use", "goto", "select", "go", "defer", "try", "finally",
];

/// Names longer than one or two letters are worth looking up.
const MIN_NAME: usize = 3;
const MAX_MEMBERS: usize = 8;

#[derive(Clone, Debug)]
pub(crate) struct Definition {
    /// Where in the text it starts, in bytes.
    pub(crate) at: usize,
    /// What the model reads about it.
    pub(crate) card: String,
}

/// The definitions found in one text, by name.
#[derive(Default)]
pub(crate) struct Definitions {
    by_name: FxHashMap<String, Vec<Definition>>,
}

/// The words of a line with where they start and end.
fn words(line: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut start = None;
    for (at, ch) in line.char_indices() {
        match (word(ch), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                found.push((from, at));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        found.push((from, line.len()));
    }
    found.retain(|&(from, _)| !line[from..].starts_with(|ch: char| ch.is_ascii_digit()));
    found
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The name `line` defines, with whether it is a type. `below` is the line
/// after it.
fn defined<'t>(line: &'t str, below: Option<&str>) -> Option<(&'t str, bool)> {
    let text = line.trim();
    if text.len() < 5
        || text.len() > 400
        || ["//", "/*", "*", "--", ";", "\"", "'", "<", "@", "%", "```"]
            .iter()
            .any(|start| text.starts_with(start))
        || (text.starts_with('#') && !text.starts_with("#define"))
    {
        return None;
    }
    let found = words(text);
    let spelled = |&(from, to): &(usize, usize)| &text[from..to];
    for (index, &(from, to)) in found.iter().take(6).enumerate() {
        let before = &text[..from];
        if before.contains(['=', ';', '"', '\'', '{', '.', ',']) {
            break;
        }
        let keyword = &text[from..to];
        let is_type = TYPES.contains(&keyword);
        if !is_type && !FUNCTIONS.contains(&keyword) {
            continue;
        }
        let mut next = index + 1;
        // A Go method names its receiver first: `func (s *Server) Run(`.
        if text[to..].trim_start().starts_with('(') {
            if keyword != "func" {
                continue;
            }
            let close = to + text[to..].find(')')?;
            next = found.iter().position(|&(start, _)| start > close)?;
            if !text[close + 1..found[next].0].trim().is_empty() {
                return None;
            }
        } else if !found.get(next).is_some_and(|&(start, _)| {
            text[to..start]
                .chars()
                .all(|ch| ch.is_whitespace() || ch == '*' || ch == '!')
                && start > to
        }) {
            continue;
        }
        let name = found.get(next)?;
        // Prose says `the type of thing`: a definition goes on in code.
        let rest = text[name.1..].trim_start();
        let coded = rest.is_empty() || rest.starts_with(['(', '{', ':', '<', '=', '[', ';', '!']);
        let inherits = ["extends", "implements", "where", "struct", "interface"]
            .iter()
            .any(|word| rest.starts_with(word));
        let shown = spelled(name);
        if shown.len() >= MIN_NAME && (coded || inherits || keyword == "define") {
            return Some((shown, is_type));
        }
        return None;
    }
    // `const name = (a, b) => {` and `const name = function (a, b) {`.
    if let [first, name, ..] = found[..]
        && ["const", "let", "var", "val"].contains(&spelled(&first))
        && let Some(value) = text[name.1..].trim_start().strip_prefix('=')
        && (value.contains("=>") || value.trim_start().starts_with("function"))
        && name.1 - name.0 >= MIN_NAME
    {
        return Some((&text[name.0..name.1], false));
    }
    // `static int name(int a) {`, or with the brace on the line below.
    let opens = text.ends_with('{')
        || (text.ends_with(')') && below.is_some_and(|below| below.trim_start().starts_with('{')));
    // A call that is given a function leaves a bracket open, and an arm of a
    // match has an arrow.
    let whole = text.matches('(').count() == text.matches(')').count();
    if !opens || !whole || text.contains("=>") || STATEMENTS.contains(&spelled(found.first()?)) {
        return None;
    }
    let paren = text.find('(')?;
    let name = found.iter().rev().find(|&&(_, to)| to <= paren)?;
    let before = &text[..name.0];
    let shown = spelled(name);
    (text[name.1..paren].trim().is_empty()
        && !before.contains(['=', '.', ';', '"', '\'', '{', '|', '!', '+'])
        && ![STATEMENTS, FUNCTIONS, TYPES]
            .iter()
            .any(|words| words.contains(&shown))
        && shown != "pub"
        && shown.len() >= MIN_NAME)
        .then_some((shown, false))
}

/// What the model reads about the definition starting at line `at`.
fn card(lines: &[&str], at: usize, is_type: bool) -> String {
    let mut text = cut(lines[at].trim(), 160).to_owned();
    // The arguments may go on over the next lines.
    let open = |text: &str| text.matches('(').count() > text.matches(')').count();
    let mut next = at + 1;
    while open(&text) && next < lines.len() && next < at + 6 {
        let more = cut(lines[next].trim(), 80);
        if !text.ends_with('(') && !more.starts_with(')') {
            text.push(' ');
        }
        text.push_str(more);
        next += 1;
    }
    if !is_type {
        return text.trim_end_matches(['{', ' ', ':']).to_owned();
    }
    let base = indent(lines[at]);
    let mut inner = None;
    let mut members = 0;
    for line in lines[next..].iter().take(60) {
        let shown = line.trim();
        let depth = indent(line);
        if shown.is_empty() || shown == "{" {
            continue;
        }
        if depth <= base {
            break;
        }
        let aside = ["//", "/*", "*", "#", "@", "}", ")", "\"", "--"]
            .iter()
            .any(|start| shown.starts_with(start));
        if aside || depth != *inner.get_or_insert(depth) {
            continue;
        }
        text.push_str("\n  ");
        text.push_str(cut(shown, 80).trim_end_matches(['{', ' ']));
        members += 1;
        if members == MAX_MEMBERS {
            break;
        }
    }
    text
}

impl Definitions {
    pub(crate) fn of(text: &str) -> Self {
        let lines: Vec<&str> = text.lines().collect();
        let mut found = Self::default();
        let mut start = 0;
        let origin = text.as_ptr() as usize;
        for (at, line) in lines.iter().enumerate() {
            if let Some((name, is_type)) = defined(line, lines.get(at + 1).copied()) {
                start = start.max(line.as_ptr() as usize - origin);
                found
                    .by_name
                    .entry(name.to_owned())
                    .or_default()
                    .push(Definition {
                        at: start,
                        card: card(&lines, at, is_type),
                    });
            }
        }
        found
    }

    #[cfg(test)]
    fn cards(&self, name: &str) -> Vec<&str> {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .map(|one| one.card.as_str())
            .collect()
    }
}

/// Definitions to choose from, and the bytes of their text that the model
/// already sees.
pub(crate) struct Source<'a> {
    pub(crate) definitions: &'a Definitions,
    pub(crate) seen: Range<usize>,
}

/// Cards for the names used in `near`, the text that ends at the caret. The
/// name used last matters most, and its card ends up last. `sources` come
/// nearest first. A name defined in many ways says little, so it is left
/// out.
pub(crate) fn definition_tokens(
    subwords: &Subwords,
    cache: &mut Cache,
    near: &str,
    sources: &[Source<'_>],
    most: usize,
) -> Vec<u16> {
    const MANY: usize = 3;
    let mut seen: FxHashSet<&str> = FxHashSet::default();
    let mut parts: Vec<Vec<u16>> = Vec::new();
    let mut left = most;
    for &(from, to) in words(near).iter().rev() {
        if left < 8 {
            break;
        }
        let name = &near[from..to];
        if name.len() < MIN_NAME || !seen.insert(name) {
            continue;
        }
        let chosen = sources.iter().find_map(|source| {
            let all = source.definitions.by_name.get(name)?;
            // In view already, or said in too many ways.
            let visible = all.iter().any(|one| source.seen.contains(&one.at));
            Some((!visible && all.len() <= MANY).then(|| &all[0]))
        });
        let Some(Some(definition)) = chosen else {
            continue;
        };
        let mut part = vec![DEFINITION];
        part.extend(encode(subwords, cache, &definition.card, CARD_TOKENS - 1));
        if part.len() <= left {
            left -= part.len();
            parts.push(part);
        }
    }
    parts.into_iter().rev().flatten().collect()
}

/// About how many bytes of the text below are in view, when the model
/// reads this many tokens of it.
pub(crate) fn seen_below(tokens: usize) -> usize {
    4 * tokens
}

/// The last `most` bytes of `text` or a little less, from a line's start.
pub(crate) fn near(text: &str, most: usize) -> &str {
    let mut start = text.len().saturating_sub(most);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if start > 0 {
        start = text[start..].find('\n').map_or(start, |at| start + at + 1);
    }
    &text[start..]
}

#[cfg(test)]
#[path = "vtcomplete_inline_notes_tests.rs"]
mod tests;
