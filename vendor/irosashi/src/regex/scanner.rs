use rustc_hash::FxHashMap as HashMap;
use std::fmt;
use std::sync::Arc;

use crate::Error;
use crate::regex::SearchOptions;
use crate::regex::prefilter::{LineMask, Prefilter};
use crate::regex::raw::{Regex, Region, Search};
use crate::regex::start::{ByteSet, Start, WORD};
use crate::regex::store::RegexStore;

/// The winning pattern of a scanner search and its capture groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Index of the winning pattern within the scanner.
    pub index: usize,
    /// Byte ranges per capture group, group 0 being the whole match.
    /// Groups that did not participate in the match are `None`.
    pub captures: Vec<Option<(usize, usize)>>,
}

impl Match {
    pub fn range(&self) -> (usize, usize) {
        self.captures[0].expect("group 0 is always set on a match")
    }

    pub fn start(&self) -> usize {
        self.range().0
    }

    pub fn end(&self) -> usize {
        self.range().1
    }
}

pub(crate) type CaptureBuf = Vec<Option<(usize, usize)>>;

/// Index of a compiled pattern within one `PatternTable`.
pub(crate) type PatternId = usize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ScanStats {
    pub compiles: u64,
    /// Patterns taken from the shared store already compiled.
    pub shared_hits: u64,
    pub searches: u64,
    pub cache_hits: u64,
    pub engine_errors: u64,
    /// Searches skipped because the pattern could not match.
    pub prefilter_skips: u64,
}

/// The last search of one pattern: valid for the same line generation and options
/// from any later start, as long as the remembered match is not behind that start.
#[derive(Debug, Default)]
struct SlotCache {
    generation: u64,
    pos: usize,
    options: SearchOptions,
    hit: bool,
    captures: CaptureBuf,
}

/// A compiled pattern and what its source says about where it can match. Immutable,
/// so sessions share it.
pub(crate) struct Pattern {
    regex: Regex,
    /// Skips searches that cannot match, such as a missing required literal.
    prefilter: Option<Prefilter>,
    /// Where a match can start. `None` sends the pattern through a search of the
    /// whole line.
    start: Option<Start>,
    /// The search option bits that can change this pattern's result: `\A` reacts to
    /// `NOT_BEGIN_STRING`, `\G` to `NOT_BEGIN_POSITION`; other patterns to neither.
    anchor_bits: SearchOptions,
    has_g_anchor: bool,
}

impl Pattern {
    pub fn new(source: &str) -> Result<Self, String> {
        let regex = Regex::new(source)?;
        let has_g_anchor = has_anchor(source, b'G');
        let mut anchor_bits = SearchOptions::NONE;
        if has_anchor(source, b'A') {
            anchor_bits = anchor_bits.union(SearchOptions::NOT_BEGIN_STRING);
        }
        if has_g_anchor {
            anchor_bits = anchor_bits.union(SearchOptions::NOT_BEGIN_POSITION);
        }
        Ok(Self {
            regex,
            prefilter: Some(Prefilter::new(source)).filter(|prefilter| !prefilter.is_empty()),
            start: Start::new(source),
            anchor_bits,
            has_g_anchor,
        })
    }
}

struct Slot {
    pattern: Arc<Pattern>,
    cache: SlotCache,
    /// The line `end` was decided for.
    checked: Option<u64>,
    /// The line lacks what a match needs from this position on.
    end: usize,
}

/// An ordered list of patterns searched together: leftmost match wins, lowest index
/// on ties. Patterns are ids into the table that built it.
#[derive(Debug, Clone)]
pub(crate) struct Scanner {
    /// Index of the scanner's `Walk` in its table.
    walk: usize,
    slots: Vec<PatternId>,
}

/// Classes of a byte next to a position: each ASCII byte, any other byte, and the
/// edge of the text.
const CLASSES: usize = 130;
const HIGH: usize = 128;
const EDGE: usize = 129;

#[inline]
fn class_of(byte: Option<&u8>) -> usize {
    match byte {
        Some(&byte) => usize::from(byte).min(HIGH),
        None => EDGE,
    }
}

/// Whether the class is a word character; `None` when that is not known.
#[inline]
fn is_word(class: usize) -> Option<bool> {
    match class {
        HIGH => None,
        EDGE => Some(false),
        ascii => Some(WORD >> ascii & 1 == 1),
    }
}

/// For each class, the patterns that allow it, as bits. Equal rows are shared.
#[derive(Default)]
struct Rows {
    row_of: Vec<u8>,
    bits: Vec<u64>,
}

impl Rows {
    fn new(words: usize, sets: &[(usize, ByteSet)]) -> Self {
        let mut rows = Self {
            row_of: Vec::with_capacity(CLASSES),
            bits: Vec::new(),
        };
        let mut row = vec![0u64; words];
        for class in 0..CLASSES {
            row.fill(0);
            for (index, set) in sets {
                let allowed = match class {
                    HIGH => set.high,
                    EDGE => set.edge,
                    ascii => set.ascii >> ascii & 1 == 1,
                };
                if allowed {
                    row[index / 64] |= 1 << (index % 64);
                }
            }
            let known = rows.bits.chunks_exact(words).position(|known| known == row);
            let id = known.unwrap_or_else(|| {
                rows.bits.extend_from_slice(&row);
                rows.bits.len() / words - 1
            });
            rows.row_of.push(id as u8);
        }
        rows
    }

    #[inline]
    fn row(&self, words: usize, class: usize) -> &[u64] {
        let at = usize::from(self.row_of[class]) * words;
        &self.bits[at..at + words]
    }
}

/// How a scanner finds the patterns with a known start: it visits each position of
/// the line once and runs only the patterns that can start there. Built on first
/// use. Also remembers how far it walked the current line, since a scanner is asked
/// again from a later position, or loses to an injection that starts earlier.
#[derive(Default)]
struct Walk {
    built: bool,
    /// Indices of the patterns without a known start.
    searched: Vec<usize>,
    /// `u64`s per row; zero when every pattern is searched.
    words: usize,
    first: Rows,
    before: Rows,
    /// Patterns that may start inside a word or between other characters.
    anywhere: Vec<u64>,
    /// The option bits that can change a result, as in `Pattern::anchor_bits`.
    anchor_bits: SearchOptions,

    generation: Option<u64>,
    options: SearchOptions,
    /// No pattern matches at a position in `from..until`.
    from: usize,
    until: usize,
    /// The match at `until` and its pattern.
    hit: Option<usize>,
    captures: CaptureBuf,
}

impl Walk {
    fn build(&mut self, scanner: &Scanner, slots: &[Slot]) {
        self.built = true;
        let mut first = Vec::new();
        let mut before = Vec::new();
        let mut anywhere = vec![0u64; scanner.slots.len().div_ceil(64)];
        for (index, &id) in scanner.slots.iter().enumerate() {
            match &slots[id].pattern.start {
                Some(start) => {
                    self.anchor_bits = self.anchor_bits.union(slots[id].pattern.anchor_bits);
                    first.push((index, start.first));
                    before.push((index, start.before));
                    if !start.boundary {
                        anywhere[index / 64] |= 1 << (index % 64);
                    }
                }
                None => self.searched.push(index),
            }
        }
        if !first.is_empty() {
            self.words = anywhere.len();
            self.first = Rows::new(self.words, &first);
            self.before = Rows::new(self.words, &before);
            self.anywhere = anywhere;
        }
    }
}

impl Scanner {
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// Every pattern a session has compiled, each once, with its last-match cache.
///
/// Searching writes the scratch region and the per-pattern caches, so a table is
/// owned by one session and never shared. The compiled objects themselves are
/// immutable and may come from a store shared with other sessions.
pub(crate) struct PatternTable {
    store: Option<Arc<RegexStore>>,
    by_source: HashMap<Arc<str>, Result<PatternId, Arc<str>>>,
    slots: Vec<Slot>,
    walks: Vec<Walk>,
    region: Region,
    stats: ScanStats,
    line_mask: LineMask,
    line_mask_generation: Option<u64>,
}

impl Default for PatternTable {
    fn default() -> Self {
        Self {
            store: None,
            by_source: HashMap::default(),
            slots: Vec::new(),
            walks: Vec::new(),
            region: Region::new(),
            stats: ScanStats::default(),
            line_mask: LineMask::default(),
            line_mask_generation: None,
        }
    }
}

impl PatternTable {
    pub fn with_store(store: Arc<RegexStore>) -> Self {
        Self {
            store: Some(store),
            ..Self::default()
        }
    }

    /// Compiles `source` on first sight; later calls return the same id.
    pub fn intern(&mut self, source: &str) -> Result<PatternId, Arc<str>> {
        if let Some(known) = self.by_source.get(source) {
            return known.clone();
        }
        let (compiled, fresh) = match &self.store {
            Some(store) => store.get_or_compile(source),
            None => (Pattern::new(source).map(Arc::new).map_err(Arc::from), true),
        };
        let result = match compiled {
            Ok(pattern) => {
                if fresh {
                    self.stats.compiles += 1;
                } else {
                    self.stats.shared_hits += 1;
                }
                self.slots.push(Slot {
                    pattern,
                    cache: SlotCache::default(),
                    checked: None,
                    end: 0,
                });
                Ok(self.slots.len() - 1)
            }
            Err(message) => Err(message),
        };
        self.by_source.insert(Arc::from(source), result.clone());
        result
    }

    /// A scanner over `sources` in order. Fails on the first pattern that does not
    /// compile, reporting its index.
    pub fn scanner(&mut self, sources: &[&str]) -> Result<Scanner, Error> {
        let mut slots = Vec::with_capacity(sources.len());
        for (index, source) in sources.iter().enumerate() {
            match self.intern(source) {
                Ok(id) => slots.push(id),
                Err(message) => {
                    return Err(Error::RegexCompilation {
                        index,
                        message: message.to_string(),
                    });
                }
            }
        }
        self.walks.push(Walk::default());
        Ok(Scanner {
            walk: self.walks.len() - 1,
            slots,
        })
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn stats(&self) -> ScanStats {
        self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = ScanStats::default();
    }

    /// Searches `text` from byte offset `start` to the end with every pattern of
    /// `scanner`, returning the winning slot index and writing its capture groups
    /// into `captures`.
    ///
    /// Always pass the full line, never a slice: lookbehind and `^` must see the
    /// real line content before `start`. `generation` identifies the text; it must
    /// change whenever the text does, since cached results are keyed on it.
    pub fn find_next_match_into(
        &mut self,
        scanner: &Scanner,
        text: &str,
        generation: u64,
        start: usize,
        options: SearchOptions,
        captures: &mut CaptureBuf,
    ) -> Option<usize> {
        debug_assert!(text.is_char_boundary(start));
        if text.is_empty() || start > text.len() {
            return None;
        }
        if !self.walks[scanner.walk].built {
            self.walks[scanner.walk].build(scanner, &self.slots);
        }
        let mut best: Option<(usize, usize)> = None;
        for position in 0..self.walks[scanner.walk].searched.len() {
            let index = self.walks[scanner.walk].searched[position];
            let id = scanner.slots[index];
            let Some(match_start) = self.search_slot(id, text, generation, start, options) else {
                continue;
            };
            if best.is_none_or(|(_, best_start)| match_start < best_start) {
                best = Some((index, match_start));
                if match_start == start {
                    break;
                }
            }
        }
        captures.clear();
        if self.walks[scanner.walk].words > 0
            && let Some(index) = self.walk(scanner, text, generation, start, options, best)
        {
            captures.extend_from_slice(&self.walks[scanner.walk].captures);
            return Some(index);
        }
        let (index, _) = best?;
        captures.extend_from_slice(&self.slots[scanner.slots[index]].cache.captures);
        Some(index)
    }

    /// The first match among the patterns with a known start that beats `best`, an
    /// index and a match start. Leaves its groups in the scanner's walk.
    fn walk(
        &mut self,
        scanner: &Scanner,
        text: &str,
        generation: u64,
        start: usize,
        options: SearchOptions,
        best: Option<(usize, usize)>,
    ) -> Option<usize> {
        let Self {
            slots,
            walks,
            region,
            stats,
            line_mask,
            line_mask_generation,
            ..
        } = self;
        let walk = &mut walks[scanner.walk];
        let bytes = text.as_bytes();
        let (best_index, last) = best.unwrap_or((usize::MAX, bytes.len()));
        let beats = |index: usize, at: usize| at < last || (at == last && index < best_index);

        let mut at = start;
        let key_options = options.intersection(walk.anchor_bits);
        // While `\G` can match, a result holds only for the start it was found from.
        let g_at_start = walk.anchor_bits.contains(SearchOptions::NOT_BEGIN_POSITION)
            && !options.contains(SearchOptions::NOT_BEGIN_POSITION);
        if !g_at_start
            && walk.options == key_options
            && walk.generation == Some(generation)
            && walk.from <= start
            && start <= walk.until
        {
            stats.cache_hits += 1;
            at = walk.until;
            if let Some(index) = walk.hit {
                return beats(index, at).then_some(index);
            }
        } else {
            walk.generation = Some(generation);
            walk.options = key_options;
            walk.from = start;
            walk.hit = None;
        }

        let words = walk.words;
        let mut before = class_of(at.checked_sub(1).and_then(|at| bytes.get(at)));
        while at <= last {
            let here = class_of(bytes.get(at));
            let first_row = walk.first.row(words, here);
            let before_row = walk.before.row(words, before);
            let inside = matches!((is_word(before), is_word(here)), (Some(a), Some(b)) if a == b);
            for word in 0..words {
                let mut candidates = first_row[word] & before_row[word];
                if inside {
                    candidates &= walk.anywhere[word];
                }
                while candidates != 0 {
                    let index = word * 64 + candidates.trailing_zeros() as usize;
                    candidates &= candidates - 1;
                    if !beats(index, at) {
                        // Positions before this one are done; this one is not.
                        walk.until = at;
                        return None;
                    }
                    let slot = &mut slots[scanner.slots[index]];
                    if slot.checked != Some(generation) {
                        slot.checked = Some(generation);
                        slot.end = match &slot.pattern.prefilter {
                            Some(prefilter) => {
                                if *line_mask_generation != Some(generation) {
                                    *line_mask = LineMask::of(text);
                                    *line_mask_generation = Some(generation);
                                }
                                prefilter.end_of_starts(text, *line_mask)
                            }
                            None => usize::MAX,
                        };
                        stats.prefilter_skips += u64::from(slot.end == 0);
                    }
                    if at >= slot.end {
                        continue;
                    }
                    stats.searches += 1;
                    let options = if at == start {
                        options
                    } else {
                        options.union(SearchOptions::NOT_BEGIN_POSITION)
                    };
                    match slot
                        .pattern
                        .regex
                        .match_at(text, at, options.bits(), region)
                    {
                        Search::Found => {
                            walk.captures.clear();
                            walk.captures
                                .extend((0..region.len()).map(|group| region.pos(group)));
                            walk.until = at;
                            walk.hit = Some(index);
                            return Some(index);
                        }
                        Search::NotFound => {}
                        Search::Failed => {
                            stats.engine_errors += 1;
                            slot.end = 0;
                        }
                    }
                }
            }
            // The last byte of the character here is what the next position follows.
            loop {
                before = class_of(bytes.get(at));
                at += 1;
                if bytes.get(at).is_none_or(|byte| byte & 0xc0 != 0x80) {
                    break;
                }
            }
        }
        walk.until = at.min(last);
        if last == bytes.len() && best.is_none() {
            // Nothing in the rest of the line, its end included.
            walk.until = at;
        }
        None
    }

    #[allow(dead_code)]
    pub fn find_next_match(
        &mut self,
        scanner: &Scanner,
        text: &str,
        generation: u64,
        start: usize,
        options: SearchOptions,
    ) -> Option<Match> {
        let mut captures = Vec::new();
        let index =
            self.find_next_match_into(scanner, text, generation, start, options, &mut captures)?;
        Some(Match { index, captures })
    }

    /// `find_next_match` for one pattern (a while pattern); the match index is 0.
    pub fn find_next_match_single(
        &mut self,
        id: PatternId,
        text: &str,
        generation: u64,
        start: usize,
        options: SearchOptions,
    ) -> Option<Match> {
        debug_assert!(text.is_char_boundary(start));
        if text.is_empty() || start > text.len() {
            return None;
        }
        self.search_slot(id, text, generation, start, options)?;
        Some(Match {
            index: 0,
            captures: self.slots[id].cache.captures.clone(),
        })
    }

    fn search_slot(
        &mut self,
        id: PatternId,
        text: &str,
        generation: u64,
        start: usize,
        options: SearchOptions,
    ) -> Option<usize> {
        let Self {
            slots,
            region,
            stats,
            line_mask,
            line_mask_generation,
            ..
        } = self;
        let slot = &mut slots[id];
        let cache = &mut slot.cache;
        let key_options = options.intersection(slot.pattern.anchor_bits);
        let cacheable =
            !slot.pattern.has_g_anchor || options.contains(SearchOptions::NOT_BEGIN_POSITION);
        if cacheable
            && cache.generation == generation
            && cache.options == key_options
            && cache.pos <= start
        {
            if !cache.hit {
                stats.cache_hits += 1;
                return None;
            }
            let cached_start = cache.captures[0].map_or(start, |(s, _)| s);
            if cached_start >= start {
                stats.cache_hits += 1;
                return Some(cached_start);
            }
        }

        stats.searches += 1;
        let found = if let Some(prefilter) = slot.pattern.prefilter.as_ref() {
            if *line_mask_generation != Some(generation) {
                *line_mask = LineMask::of(text);
                *line_mask_generation = Some(generation);
            }
            if !prefilter.may_match(text, *line_mask, start, options) {
                stats.prefilter_skips += 1;
                Search::NotFound
            } else {
                slot.pattern
                    .regex
                    .search(text, start, options.bits(), region)
            }
        } else {
            slot.pattern
                .regex
                .search(text, start, options.bits(), region)
        };
        cache.generation = generation;
        cache.pos = start;
        cache.options = key_options;
        cache.captures.clear();
        match found {
            Search::Found => {
                cache.hit = true;
                cache
                    .captures
                    .extend((0..region.len()).map(|i| region.pos(i)));
                cache.captures.first().copied().flatten().map(|(s, _)| s)
            }
            Search::NotFound => {
                cache.hit = false;
                None
            }
            Search::Failed => {
                stats.engine_errors += 1;
                cache.hit = false;
                None
            }
        }
    }
}

impl fmt::Debug for PatternTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PatternTable({} patterns)", self.slots.len())
    }
}

/// vscode-oniguruma never caches a pattern containing `\G` while `\G` can fire, since
/// its meaning depends on the search start; with `NOT_BEGIN_POSITION` the anchor is
/// dead and the pattern behaves like vscode-textmate's rewritten `G0` variant. Like
/// upstream, an escaped backslash before the letter also counts.
fn has_anchor(source: &str, letter: u8) -> bool {
    source
        .as_bytes()
        .windows(2)
        .any(|pair| pair == [b'\\', letter])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_on_one_store_share_regexes_but_not_caches() {
        let store = Arc::new(RegexStore::default());
        let mut a = PatternTable::with_store(Arc::clone(&store));
        let mut b = PatternTable::with_store(store);
        let scanner_a = a.scanner(&["b+", "c"]).unwrap();
        let scanner_b = b.scanner(&["b+", "c"]).unwrap();
        assert_eq!((a.stats().compiles, a.stats().shared_hits), (2, 0));
        assert_eq!((b.stats().compiles, b.stats().shared_hits), (0, 2));
        assert!(Arc::ptr_eq(&a.slots[0].pattern, &b.slots[0].pattern));

        let found = a.find_next_match(&scanner_a, "abbc", 1, 0, SearchOptions::NONE);
        assert_eq!(found.unwrap().range(), (1, 3));
        a.find_next_match(&scanner_a, "abbc", 1, 0, SearchOptions::NONE);
        assert!(a.stats().cache_hits > 0);

        let found = b.find_next_match(&scanner_b, "xxc", 1, 0, SearchOptions::NONE);
        assert_eq!(found.unwrap().range(), (2, 3));
        assert_eq!(b.stats().cache_hits, 0);
    }
}
