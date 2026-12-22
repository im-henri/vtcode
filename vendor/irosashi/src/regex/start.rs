//! Where a match of a pattern can start, derived from the pattern's source.
//!
//! A scanner tries many patterns against a line. Most of them can start only at
//! a few bytes: a keyword at its first letter after a word boundary, a string at
//! its quote. Knowing that for every pattern lets the scanner walk the line once
//! and run the engine only where a pattern can match, instead of searching the
//! rest of the line with each pattern in turn.
//!
//! The analysis over-approximates: it may allow a start that never matches, but
//! it never excludes one that does. A construct it does not fully understand
//! yields `None`, and the scanner searches that pattern as before.

/// A set of bytes at one position of the text. All bytes of non-ASCII characters
/// count as one member, and so does the edge of the text (its start for the byte
/// before a position, its end for the byte at a position).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ByteSet {
    pub ascii: u128,
    pub high: bool,
    pub edge: bool,
}

const fn range(lo: u8, hi: u8) -> u128 {
    let mut bits = 0;
    let mut byte = lo;
    while byte <= hi {
        bits |= 1u128 << byte;
        byte += 1;
    }
    bits
}

const DIGIT: u128 = range(b'0', b'9');
const UPPER: u128 = range(b'A', b'Z');
const LOWER: u128 = range(b'a', b'z');
pub(crate) const WORD: u128 = DIGIT | UPPER | LOWER | (1 << b'_');
const SPACE: u128 = range(0x09, 0x0d) | (1 << b' ');
const HEX: u128 = DIGIT | range(b'a', b'f') | range(b'A', b'F');
const NEWLINE: u128 = 1 << b'\n';

impl ByteSet {
    const NONE: Self = Self::ascii(0);
    pub const ALL: Self = Self {
        ascii: u128::MAX,
        high: true,
        edge: true,
    };
    /// Any character, but not the end of the text.
    const ANY_CHAR: Self = Self::with_high(u128::MAX);
    const LINE_EDGE: Self = Self {
        ascii: NEWLINE,
        high: false,
        edge: true,
    };

    const fn ascii(ascii: u128) -> Self {
        Self {
            ascii,
            high: false,
            edge: false,
        }
    }

    const fn with_high(ascii: u128) -> Self {
        Self {
            ascii,
            high: true,
            edge: false,
        }
    }

    fn char(c: char) -> Self {
        if c.is_ascii() {
            Self::ascii(1 << c as u32)
        } else {
            Self::with_high(0)
        }
    }

    fn union(self, other: Self) -> Self {
        Self {
            ascii: self.ascii | other.ascii,
            high: self.high | other.high,
            edge: self.edge | other.edge,
        }
    }

    fn intersection(self, other: Self) -> Self {
        Self {
            ascii: self.ascii & other.ascii,
            high: self.high & other.high,
            edge: self.edge & other.edge,
        }
    }

    /// Everything except the ASCII members. The other members stay: a set's
    /// non-ASCII part is approximate, so its complement is unknown.
    fn without_ascii(ascii: u128) -> Self {
        Self {
            ascii: !ascii,
            high: true,
            edge: true,
        }
    }

    /// Adds what case folding can match for the set's characters.
    fn folded(self) -> Self {
        if self.high {
            // `ß` matches `ss`, and other characters fold to ASCII letters too.
            return Self {
                ascii: self.ascii | UPPER | LOWER,
                ..self
            };
        }
        let letters = self.ascii & (UPPER | LOWER);
        Self {
            ascii: self.ascii | ((letters & UPPER) << 32) | ((letters & LOWER) >> 32),
            high: letters != 0,
            edge: self.edge,
        }
    }
}

/// The starts a match can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Start {
    /// The byte at the start, or the edge for the end of the text.
    pub first: ByteSet,
    /// The byte before the start, or the edge for the start of the text.
    pub before: ByteSet,
    /// The start is a word boundary.
    pub boundary: bool,
}

impl Start {
    /// `None` when unsure, or when the answer rules out too little to help.
    pub(crate) fn new(source: &str) -> Option<Self> {
        let mut parser = Parser {
            chars: source.chars().peekable(),
            depth: 0,
            branched: false,
        };
        let lead = parser.alternatives(Flags::default())?;
        if parser.chars.next().is_some() {
            return None;
        }
        let first = if lead.empty { ByteSet::ALL } else { lead.first };
        let selective = first.ascii.count_ones() <= 100
            || lead.before.ascii.count_ones() <= 64
            || lead.boundary;
        selective.then_some(Self {
            first,
            before: lead.before,
            boundary: lead.boundary,
        })
    }
}

/// What one part of a pattern implies for the position where it starts.
#[derive(Debug, Clone, Copy)]
struct Lead {
    /// Bytes the part can have at its start, unless it is `empty`.
    first: ByteSet,
    /// The part can match without looking at the byte at its start.
    empty: bool,
    before: ByteSet,
    boundary: bool,
    /// The part never consumes anything.
    zero_width: bool,
    /// The part matches exactly the ASCII characters in `first`, one at a time,
    /// under no further condition. Non-ASCII members remain approximate.
    exact_char: bool,
}

impl Lead {
    /// Nothing known: matches anywhere, may consume.
    const UNKNOWN: Self = Self {
        first: ByteSet::NONE,
        empty: true,
        before: ByteSet::ALL,
        boundary: false,
        zero_width: false,
        exact_char: false,
    };
    /// May consume any text or none.
    const ANYTHING: Self = Self {
        first: ByteSet::ALL,
        ..Self::UNKNOWN
    };
    /// Matches without consuming, anywhere.
    const ASSERTION: Self = Self {
        zero_width: true,
        ..Self::UNKNOWN
    };

    fn one_of(first: ByteSet, exact_char: bool) -> Self {
        Self {
            first,
            empty: false,
            exact_char,
            ..Self::UNKNOWN
        }
    }

    fn literal(c: char, flags: Flags) -> Self {
        Self::chars(ByteSet::char(c), true, flags)
    }

    fn chars(set: ByteSet, exact: bool, flags: Flags) -> Self {
        if flags.fold {
            Self::one_of(set.folded(), false)
        } else {
            Self::one_of(set, exact)
        }
    }

    /// An assertion about the byte at the position.
    fn at(first: ByteSet) -> Self {
        Self {
            first,
            empty: false,
            ..Self::ASSERTION
        }
    }

    fn before(before: ByteSet) -> Self {
        Self {
            before,
            ..Self::ASSERTION
        }
    }

    /// Either of two alternatives.
    fn or(self, other: Self) -> Self {
        Self {
            first: self.first.union(other.first),
            empty: self.empty || other.empty,
            before: self.before.union(other.before),
            boundary: self.boundary && other.boundary,
            zero_width: self.zero_width && other.zero_width,
            exact_char: self.exact_char && other.exact_char,
        }
    }

    fn optional(self) -> Self {
        Self {
            zero_width: self.zero_width,
            first: self.first,
            ..Self::UNKNOWN
        }
    }
}

/// Combines the parts of a sequence, left to right.
struct Sequence {
    /// Every part so far consumed nothing, so the next one is at the start.
    at_start: bool,
    /// Assertions at the start: the byte there is in this set.
    asserted: ByteSet,
    before: ByteSet,
    boundary: bool,
    first: ByteSet,
    /// A part that looks at the first byte was reached on every path.
    closed: bool,
    zero_width: bool,
    parts: usize,
    only: Lead,
}

impl Sequence {
    fn new() -> Self {
        Self {
            at_start: true,
            asserted: ByteSet::ALL,
            before: ByteSet::ALL,
            boundary: false,
            first: ByteSet::NONE,
            closed: false,
            zero_width: true,
            parts: 0,
            only: Lead::ASSERTION,
        }
    }

    fn push(&mut self, part: Lead) {
        self.parts += 1;
        self.only = part;
        self.zero_width &= part.zero_width;
        if self.at_start {
            self.before = self.before.intersection(part.before);
            self.boundary |= part.boundary;
            if part.zero_width {
                if !part.empty {
                    self.asserted = self.asserted.intersection(part.first);
                }
                return;
            }
            self.at_start = false;
        }
        if !self.closed {
            self.first = self.first.union(part.first);
            self.closed = !part.empty;
        }
    }

    fn finish(self) -> Lead {
        let constrained = self.asserted != ByteSet::ALL;
        Lead {
            first: if self.closed {
                self.first.intersection(self.asserted)
            } else if constrained {
                self.asserted
            } else {
                self.first
            },
            empty: !self.closed && !constrained,
            before: self.before,
            boundary: self.boundary,
            zero_width: self.zero_width,
            exact_char: self.parts == 1 && self.only.exact_char,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Flags {
    /// `(?i)`
    fold: bool,
    /// `(?x)`
    extended: bool,
}

struct Parser<'s> {
    chars: std::iter::Peekable<std::str::Chars<'s>>,
    depth: usize,
    /// The alternatives parsed last were more than one.
    branched: bool,
}

impl Parser<'_> {
    /// Parses alternatives up to an unmatched `)` or the end.
    fn alternatives(&mut self, mut flags: Flags) -> Option<Lead> {
        // Patterns come from installed grammars: bound the recursion.
        self.depth += 1;
        if self.depth > 100 {
            return None;
        }
        let mut result: Option<Lead> = None;
        let mut sequence = Sequence::new();
        loop {
            let Some(&c) = self.chars.peek() else { break };
            if c == ')' {
                break;
            }
            self.chars.next();
            if c == '|' {
                let done = std::mem::replace(&mut sequence, Sequence::new()).finish();
                result = Some(result.map_or(done, |result| result.or(done)));
                continue;
            }
            if flags.extended {
                if c.is_ascii_whitespace() || c == '\x0b' {
                    continue;
                }
                if c == '#' {
                    for c in self.chars.by_ref() {
                        if c == '\n' {
                            break;
                        }
                    }
                    continue;
                }
            }
            let part = match c {
                '(' => match self.group(flags)? {
                    Group::Part(part) => part,
                    Group::Comment => continue,
                    // `(?i)` holds for the rest of the enclosing group. After
                    // other parts it also changes how `|` binds.
                    Group::Options(changed) => {
                        if result.is_none() && sequence.parts == 0 {
                            flags = changed;
                            continue;
                        }
                        let rest = self.alternatives(changed)?;
                        if self.branched {
                            return None;
                        }
                        sequence.push(rest);
                        break;
                    }
                },
                '[' => self.class(flags)?,
                '\\' => self.escape(flags)?,
                '.' => Lead::one_of(ByteSet::ANY_CHAR, false),
                '^' => Lead::before(ByteSet::LINE_EDGE),
                '$' => Lead::at(ByteSet::LINE_EDGE),
                '?' | '*' | '+' => return None,
                '{' if self.interval_follows() => return None,
                c => Lead::literal(c, flags),
            };
            if flags.extended {
                // Whether a quantifier may follow whitespace or a comment is
                // unclear; look past them and give up if one does.
                let mut probe = self.chars.clone();
                let mut skipped = false;
                while probe
                    .next_if(|c| c.is_ascii_whitespace() || *c == '\x0b')
                    .is_some()
                {
                    skipped = true;
                }
                if skipped && matches!(probe.peek(), Some('?' | '*' | '+' | '{')) {
                    return None;
                }
            }
            sequence.push(match self.quantifier()? {
                Repeat::Once => part,
                Repeat::Optional => part.optional(),
                Repeat::Several => Lead {
                    exact_char: false,
                    ..part
                },
            });
        }
        self.depth -= 1;
        self.branched = result.is_some();
        let last = sequence.finish();
        Some(result.map_or(last, |result| result.or(last)))
    }

    fn quantifier(&mut self) -> Option<Repeat> {
        let mut result = Repeat::Once;
        loop {
            let optional = match self.chars.peek() {
                Some('?' | '*') => {
                    self.chars.next();
                    true
                }
                Some('+') => {
                    self.chars.next();
                    false
                }
                Some('{') => {
                    let mut probe = self.chars.clone();
                    self.chars.next();
                    // Not an interval: a literal brace, for the caller.
                    if !self.interval_follows() {
                        std::mem::swap(&mut self.chars, &mut probe);
                        return Some(result);
                    }
                    self.interval()? == 0
                }
                _ => return Some(result),
            };
            // Whether a following `?` or `+` is a suffix or a quantifier of
            // its own, reading it as one only widens the result.
            result = if optional || matches!(result, Repeat::Optional) {
                Repeat::Optional
            } else {
                Repeat::Several
            };
        }
    }

    /// Whether what follows a `{` could make it an interval.
    fn interval_follows(&mut self) -> bool {
        matches!(self.chars.peek(), Some('0'..='9' | ','))
    }

    /// The minimum of `{n}`, `{n,}`, `{n,m}` or `{,m}`, after its brace.
    fn interval(&mut self) -> Option<u32> {
        let minimum = self.digits();
        let mut maximum = String::new();
        if self.chars.next_if_eq(&',').is_some() {
            maximum = self.digits();
        }
        if self.chars.next()? != '}' || (minimum.is_empty() && maximum.is_empty()) {
            return None;
        }
        if minimum.is_empty() {
            return Some(0);
        }
        let minimum: u32 = minimum.parse().ok()?;
        // `{5,2}` swaps its bounds and turns possessive.
        Some(if maximum.is_empty() {
            minimum
        } else {
            minimum.min(maximum.parse().ok()?)
        })
    }

    fn digits(&mut self) -> String {
        let mut digits = String::new();
        while let Some(c) = self.chars.next_if(char::is_ascii_digit) {
            digits.push(c);
        }
        digits
    }

    fn closed_alternatives(&mut self, flags: Flags) -> Option<Lead> {
        let lead = self.alternatives(flags)?;
        (self.chars.next()? == ')').then_some(lead)
    }

    /// A group, after its `(`.
    fn group(&mut self, flags: Flags) -> Option<Group> {
        if self.chars.peek() == Some(&'*') {
            return None;
        }
        if self.chars.next_if_eq(&'?').is_none() {
            return self.closed_alternatives(flags).map(Group::Part);
        }
        let part = match self.chars.next()? {
            ':' => self.closed_alternatives(flags)?,
            '>' => self.closed_alternatives(flags)?,
            '=' => {
                let inner = self.closed_alternatives(flags)?;
                Lead {
                    zero_width: true,
                    exact_char: false,
                    ..inner
                }
            }
            '!' => {
                let inner = self.closed_alternatives(flags)?;
                if inner.exact_char {
                    Lead::at(ByteSet::without_ascii(inner.first.ascii))
                } else {
                    Lead::ASSERTION
                }
            }
            '#' => loop {
                match self.chars.next()? {
                    '\\' => {
                        self.chars.next()?;
                    }
                    ')' => return Some(Group::Comment),
                    _ => {}
                }
            },
            '<' => match self.chars.next()? {
                '=' => {
                    let inner = self.closed_alternatives(flags)?;
                    if inner.exact_char {
                        Lead::before(inner.first)
                    } else {
                        Lead::ASSERTION
                    }
                }
                '!' => {
                    let inner = self.closed_alternatives(flags)?;
                    if inner.exact_char {
                        Lead::before(ByteSet::without_ascii(inner.first.ascii))
                    } else {
                        Lead::ASSERTION
                    }
                }
                c if c.is_ascii_alphabetic() || c == '_' => {
                    while let Some(c) = self.chars.next() {
                        if c == '>' {
                            break;
                        }
                        if !(c.is_ascii_alphanumeric() || c == '_') {
                            return None;
                        }
                    }
                    self.closed_alternatives(flags)?
                }
                _ => return None,
            },
            c @ ('-' | 'i' | 'm' | 'x') => {
                let mut changed = flags;
                let mut turn_on = c != '-';
                match c {
                    'i' => changed.fold = true,
                    'x' => changed.extended = true,
                    _ => {}
                }
                loop {
                    match self.chars.next()? {
                        '-' => turn_on = false,
                        'i' => changed.fold = turn_on,
                        'x' => changed.extended = turn_on,
                        'm' => {}
                        ':' => break self.closed_alternatives(changed)?,
                        ')' => return Some(Group::Options(changed)),
                        _ => return None,
                    }
                }
            }
            _ => return None,
        };
        Some(Group::Part(part))
    }

    /// A character class, after its `[`.
    fn class(&mut self, flags: Flags) -> Option<Lead> {
        let (set, exact) = self.class_set(0)?;
        Some(Lead::chars(set, exact, flags))
    }

    /// The members of a class and whether its ASCII members are exact.
    fn class_set(&mut self, depth: usize) -> Option<(ByteSet, bool)> {
        if depth > 20 {
            return None;
        }
        let negated = self.chars.next_if_eq(&'^').is_some();
        let mut set = ByteSet::NONE;
        let mut exact = true;
        // The last single character, which may turn out to start a range.
        let mut pending: Option<char> = None;
        // A leading `]` is a member. Without another one to close the class the
        // pattern does not compile, and this gives up at its end.
        let mut first = true;
        // Only part of the members remain after an intersection.
        let mut intersected = false;
        loop {
            let c = self.chars.next()?;
            let start = std::mem::replace(&mut first, false);
            let member = match c {
                ']' if !start => break,
                '[' if self.chars.peek() == Some(&':') => {
                    self.chars.next();
                    pending = None;
                    let (members, exact_members) = self.posix_bracket()?;
                    set = set.union(members);
                    exact &= exact_members;
                    continue;
                }
                '[' => {
                    pending = None;
                    let (members, exact_members) = self.class_set(depth + 1)?;
                    set = set.union(members);
                    exact &= exact_members;
                    continue;
                }
                '&' if self.chars.peek() == Some(&'&') => {
                    self.chars.next();
                    intersected = true;
                    pending = None;
                    first = true;
                    continue;
                }
                '-' if pending.is_some() && self.chars.peek() != Some(&']') => {
                    let lo = pending.take()?;
                    let hi = match self.chars.next()? {
                        '[' => return None,
                        '\\' => match self.class_escape()? {
                            Member::Char(hi) => hi,
                            Member::Set(..) => return None,
                        },
                        hi => hi,
                    };
                    if lo > hi {
                        return None;
                    }
                    if lo.is_ascii() {
                        set.ascii |= range(lo as u8, if hi.is_ascii() { hi as u8 } else { 127 });
                    }
                    set.high |= !hi.is_ascii();
                    continue;
                }
                '\\' => self.class_escape()?,
                c => Member::Char(c),
            };
            match member {
                Member::Char(c) => {
                    set = set.union(ByteSet::char(c));
                    pending = Some(c);
                }
                Member::Set(members, exact_members) => {
                    set = set.union(members);
                    exact &= exact_members;
                    pending = None;
                }
            }
        }
        if intersected {
            return Some((ByteSet::ANY_CHAR, false));
        }
        if !negated {
            return Some((set, exact));
        }
        Some(if exact {
            (ByteSet::with_high(!set.ascii), true)
        } else {
            (ByteSet::ANY_CHAR, false)
        })
    }

    /// `[:name:]`, after its `[:`.
    fn posix_bracket(&mut self) -> Option<(ByteSet, bool)> {
        let negated = self.chars.next_if_eq(&'^').is_some();
        let mut name = String::new();
        while let Some(c) = self.chars.next_if(char::is_ascii_alphanumeric) {
            name.push(c);
        }
        if self.chars.next()? != ':' || self.chars.next()? != ']' {
            return None;
        }
        Some(match named_class(&name) {
            Some(ascii) if !negated => (ByteSet::with_high(ascii), true),
            Some(ascii) => (ByteSet::with_high(!ascii), true),
            None => (ByteSet::ANY_CHAR, false),
        })
    }

    /// An escape inside a class, after its backslash.
    fn class_escape(&mut self) -> Option<Member> {
        let c = self.chars.next()?;
        if let Some((set, exact)) = self.type_escape(c)? {
            return Some(Member::Set(set, exact));
        }
        if c == 'b' {
            return Some(Member::Char('\x08'));
        }
        self.char_escape(c).map(Member::Char)
    }

    /// `\d`, `\p{...}` and similar; `Some(None)` for any other escape.
    #[allow(clippy::option_option)]
    fn type_escape(&mut self, c: char) -> Option<Option<(ByteSet, bool)>> {
        let positive = |ascii| Some(Some((ByteSet::with_high(ascii), true)));
        match c {
            'd' => positive(DIGIT),
            'D' => positive(!DIGIT),
            'w' => positive(WORD),
            'W' => positive(!WORD),
            's' => positive(SPACE),
            'S' => positive(!SPACE),
            'h' => Some(Some((ByteSet::ascii(HEX), true))),
            'H' => positive(!HEX),
            'p' | 'P' => {
                if self.chars.next()? != '{' {
                    return None;
                }
                let mut name = String::new();
                loop {
                    match self.chars.next()? {
                        '}' => break,
                        c if c.is_ascii() => name.push(c),
                        _ => return None,
                    }
                }
                Some(Some(match named_class(&name) {
                    Some(ascii) if c == 'p' => (ByteSet::with_high(ascii), true),
                    _ => (ByteSet::ANY_CHAR, false),
                }))
            }
            _ => Some(None),
        }
    }

    /// An escape that stands for one character.
    fn char_escape(&mut self, c: char) -> Option<char> {
        Some(match c {
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            'f' => '\x0c',
            'v' => '\x0b',
            'a' => '\x07',
            'e' => '\x1b',
            'x' => {
                let braced = self.chars.next_if_eq(&'{').is_some();
                let mut digits = String::new();
                while digits.len() < if braced { 8 } else { 2 }
                    && let Some(c) = self.chars.next_if(char::is_ascii_hexdigit)
                {
                    digits.push(c);
                }
                if braced && self.chars.next()? != '}' {
                    return None;
                }
                let value = u32::from_str_radix(&digits, 16).ok()?;
                // `\x80` and up without braces is a raw byte.
                if !braced && value >= 0x80 {
                    return None;
                }
                char::from_u32(value)?
            }
            c if !c.is_ascii_alphanumeric() && c.is_ascii() => c,
            _ => return None,
        })
    }

    /// An escape outside a class, after its backslash.
    fn escape(&mut self, flags: Flags) -> Option<Lead> {
        let c = self.chars.next()?;
        if let Some((set, exact)) = self.type_escape(c)? {
            return Some(Lead::chars(set, exact, flags));
        }
        Some(match c {
            'b' => Lead {
                boundary: true,
                ..Lead::ASSERTION
            },
            // The caller decides where `\G` holds.
            'B' | 'G' => Lead::ASSERTION,
            'A' => Lead::before(ByteSet {
                edge: true,
                ..ByteSet::NONE
            }),
            'z' => Lead::at(ByteSet {
                edge: true,
                ..ByteSet::NONE
            }),
            'Z' => Lead::at(ByteSet::LINE_EDGE),
            'R' => Lead::one_of(ByteSet::with_high(range(0x0a, 0x0d)), false),
            'N' | 'O' | 'X' => Lead::one_of(ByteSet::ANY_CHAR, false),
            // A backreference can be empty and can repeat any text.
            '1'..='9' => {
                if self.chars.peek().is_some_and(char::is_ascii_digit) {
                    return None;
                }
                Lead::ANYTHING
            }
            // A named reference or a subexpression call.
            'k' | 'g' => {
                if self.chars.next()? != '<' {
                    return None;
                }
                while self.chars.next()? != '>' {}
                Lead::ANYTHING
            }
            c => Lead::literal(self.char_escape(c)?, flags),
        })
    }
}

enum Member {
    Char(char),
    Set(ByteSet, bool),
}

enum Group {
    Part(Lead),
    Comment,
    Options(Flags),
}

enum Repeat {
    Once,
    Optional,
    Several,
}

/// The ASCII members of a POSIX bracket or a Unicode property.
fn named_class(name: &str) -> Option<u128> {
    Some(match name.to_ascii_lowercase().as_str() {
        "alpha" | "l" | "letter" => UPPER | LOWER,
        "alnum" => UPPER | LOWER | DIGIT,
        "digit" | "nd" => DIGIT,
        "upper" | "lu" => UPPER,
        "lower" | "ll" => LOWER,
        "space" => SPACE,
        "xdigit" => HEX,
        "word" => WORD,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regex::prefilter::{LineMask, Prefilter};
    use crate::regex::raw::{OPTION_NONE, Regex, Region, Search};

    fn allows(start: &Start, text: &str, at: usize) -> bool {
        let bytes = text.as_bytes();
        let member = |set: &ByteSet, byte: Option<u8>| match byte {
            None => set.edge,
            Some(byte) if byte < 128 => set.ascii >> byte & 1 == 1,
            Some(_) => set.high,
        };
        let word = |byte: Option<u8>| match byte {
            None => Some(false),
            Some(byte) if byte < 128 => Some(WORD >> byte & 1 == 1),
            Some(_) => None,
        };
        let here = bytes.get(at).copied();
        let before = at.checked_sub(1).map(|at| bytes[at]);
        member(&start.first, here)
            && member(&start.before, before)
            && (!start.boundary
                || match (word(before), word(here)) {
                    (Some(before), Some(here)) => before != here,
                    _ => true,
                })
    }

    /// Whenever the engine finds a match, the analysis must allow its start, and
    /// so must the check for required text.
    fn check(pattern: &str, texts: &[&str]) {
        let start = Start::new(pattern);
        let prefilter = Prefilter::new(pattern);
        let Ok(regex) = Regex::new(pattern) else {
            return;
        };
        let mut region = Region::new();
        for text in texts {
            let end = prefilter.end_of_starts(text, LineMask::of(text));
            for from in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
                if let Search::Found = regex.search(text, from, OPTION_NONE, &mut region) {
                    let at = region.pos(0).unwrap().0;
                    assert!(
                        at < end && start.is_none_or(|start| allows(&start, text, at)),
                        "{pattern:?} matches {text:?} at {at}, outside {start:?} {prefilter:?}"
                    );
                }
            }
        }
    }

    const TEXTS: &[&str] = &[
        "fn main() { let x = \"a\\n\"; } // done\n",
        "#include <stdio.h> /* é ß ſ K */ IF if İ\n",
        "  - key: 'value' [link](url) `code` **b**\n",
        "a.b::c<T>(0x1F, 1.5e-3, 077) && !x || y ^ z % $w @k\n",
        "\t]}){([;,?~-+=|\\ _under ss SS ﬀ ff k s\n",
        "",
        "x",
    ];

    #[test]
    fn never_excludes_a_match_of_handwritten_patterns() {
        for pattern in [
            r"\b(if|else)\b",
            r"(?i)\bif\b",
            r"(?i:k)",
            r"(?i)[k-s]+",
            r"(?i)ß",
            r"^\s*#",
            r"$",
            r"\s*$",
            r"(?=$|x)",
            r"(?<!\w)x",
            r"(?<=\()\w",
            r"(?<![\w.])\d+",
            r"[^\s]",
            r"[^\w\s]+",
            r"(?x) a # c)omment
              | \( ",
            r"x{0,2}y",
            r"x{2}?y",
            r"\p{L}+",
            r"[[:alpha:]_]\w*",
            r"(?!a)\w",
            r"(?:\b|\()a",
            r"\h+",
            r"(a)?\1b",
            r"\x41|\x{42}|\t",
            r"(?=\w)[a-f]",
            r"(?:^|\G)x",
            r"(?>/\*)",
            r"(?<name>q)?z",
            r"[\]\[]",
            r"[a-]",
            r"(?#note)a",
            r"(?-i:a)",
            r"[+-]?\d",
            r"\R",
            r"\z",
            r"(?!$)",
            r"((?<=x)|y)z",
            r"(?:(?=a)|b)",
            r"x*+a",
            r"(\b)?a",
            r"()",
            r"[]x[]",
            r"[^]x]",
            r"[a-z&&[^k]]",
            r"x{1,0}y",
            r"\A\s*#",
            r"(a|\A)f",
            r"\Ga",
            r"(?<p>[a-c])\k<p>?b",
            r"(a)\g<1>?",
        ] {
            check(pattern, TEXTS);
        }
    }

    #[test]
    fn useful_starts_are_derived() {
        let start = Start::new(r"(?<!\.)\b(if|else)\b").unwrap();
        assert_eq!(start.first, ByteSet::ascii(1 << b'i' | 1 << b'e'));
        assert!(start.boundary && start.before.ascii >> b'.' & 1 == 0);
        let start = Start::new(r"^\s*(#)").unwrap();
        assert_eq!(start.before, ByteSet::LINE_EDGE);
        assert_eq!(Start::new(r"$").unwrap().first, ByteSet::LINE_EDGE);
        assert_eq!(Start::new(r".*x"), None);
        assert_eq!(Start::new(r"\g<x>"), None);
        assert_eq!(Start::new(r"\Kx"), None);
        assert_eq!(Start::new(r"a(?i)b|c"), None);
    }

    /// Every pattern of every bundled grammar against text that exercises them.
    #[test]
    fn never_excludes_a_match_of_a_bundled_pattern() {
        fn patterns(value: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
            match value {
                serde_json::Value::Object(map) => {
                    for (key, value) in map {
                        if let ("match" | "begin" | "end" | "while", Some(source)) =
                            (key.as_str(), value.as_str())
                        {
                            out.insert(source.to_owned());
                        }
                        patterns(value, out);
                    }
                }
                serde_json::Value::Array(list) => {
                    list.iter().for_each(|value| patterns(value, out));
                }
                _ => {}
            }
        }
        fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                if entry.path().is_dir() {
                    files(&entry.path(), out);
                } else if entry.path().extension().is_some_and(|ext| ext == "json") {
                    out.push(entry.path());
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../grammars");
        let mut paths = Vec::new();
        files(&root, &mut paths);
        let mut sources = std::collections::BTreeSet::new();
        for path in &paths {
            if let Ok(value) = serde_json::from_slice(&std::fs::read(path).unwrap()) {
                patterns(&value, &mut sources);
            }
        }
        assert!(sources.len() > 1000, "{} patterns", sources.len());
        let derived = sources.iter().filter(|s| Start::new(s).is_some()).count();
        println!("{derived} of {} patterns have a known start", sources.len());
        // Fragments of the patterns themselves reach far more of them than
        // ordinary text: they contain the keywords and delimiters.
        let fragments: Vec<String> = sources
            .iter()
            .step_by(sources.len() / 150)
            .map(|source| {
                let mut text: String = source
                    .replace(['|', '(', ')', '\\', '?', ':'], " ")
                    .chars()
                    .take(160)
                    .collect();
                text.push('\n');
                text
            })
            .collect();
        let mut texts: Vec<&str> = TEXTS.to_vec();
        texts.extend(fragments.iter().map(String::as_str));
        let sources: Vec<String> = sources.into_iter().collect();
        std::thread::scope(|scope| {
            for chunk in sources.chunks(sources.len().div_ceil(8)) {
                let texts = &texts;
                scope.spawn(move || chunk.iter().for_each(|source| check(source, texts)));
            }
        });
    }
}
