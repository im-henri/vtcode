//! Exact, cheap rejections that skip a regex search which cannot match.
//!
//! A scanner searches every pattern of a rule from the current position to the
//! end of the line. Many patterns need text that the line does not contain, yet
//! a backtracking engine still tries them at every position: a Rust grammar
//! pattern for `ident::<T>(` costs microseconds per call on lines without `::<`.
//!
//! The analysis is deliberately conservative. Whenever a pattern uses a
//! construct it does not fully understand, it derives nothing and the engine
//! searches as before. A rejection therefore never changes a result.

use crate::regex::SearchOptions;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LineMask {
    pub ascii: u128,
    pub has_non_ascii: bool,
}

impl LineMask {
    #[inline]
    pub(crate) fn of(text: &str) -> Self {
        let mut ascii = 0u128;
        let mut has_non_ascii = false;
        for &b in text.as_bytes() {
            if b < 128 {
                ascii |= 1u128 << b;
            } else {
                has_non_ascii = true;
            }
        }
        Self {
            ascii,
            has_non_ascii,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CharSet {
    ascii: u128,
    non_ascii: bool,
}

impl CharSet {
    const fn range(lo: u8, hi: u8, non_ascii: bool) -> Self {
        let mut ascii = 0u128;
        let mut b = lo;
        while b <= hi && b < 128 {
            ascii |= 1u128 << b;
            if b == 127 {
                break;
            }
            b += 1;
        }
        Self { ascii, non_ascii }
    }

    const ASCII_DIGITS: Self = Self::range(b'0', b'9', true);
    const ASCII_SPACE: Self = Self {
        ascii: (1u128 << b' ')
            | (1u128 << b'\t')
            | (1u128 << b'\n')
            | (1u128 << b'\r')
            | (1u128 << 0x0b)
            | (1u128 << 0x0c),
        non_ascii: true,
    };
    const ASCII_WORD: Self = Self {
        ascii: Self::range(b'0', b'9', false).ascii
            | Self::range(b'A', b'Z', false).ascii
            | Self::range(b'a', b'z', false).ascii
            | (1u128 << b'_'),
        non_ascii: true,
    };

    fn add_char(&mut self, c: char) {
        if c.is_ascii() {
            self.ascii |= 1u128 << (c as u8);
        } else {
            self.non_ascii = true;
        }
    }

    fn union(&mut self, other: Self) {
        self.ascii |= other.ascii;
        self.non_ascii |= other.non_ascii;
    }

    fn rank(self) -> (bool, u32) {
        (self.non_ascii, self.ascii.count_ones())
    }

    fn is_useful(self) -> bool {
        self.ascii != 0 && (self.non_ascii || self.ascii != u128::MAX)
    }

    fn is_empty(self) -> bool {
        self.ascii == 0 && !self.non_ascii
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Prefilter {
    /// Every match contains all of these ASCII bytes.
    required_ascii: u128,
    /// Every match contains at least one byte from each of these sets (unless
    /// its `non_ascii` is set and the line contains non-ASCII bytes).
    any_of: Box<[CharSet]>,
    /// Every match contains one of these texts at or after its own start.
    literal: Option<Box<[Box<str>]>>,
    /// Every match starts at the beginning of a line, or at `\G` when allowed.
    line_start: Option<LineStart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineStart {
    Caret,
    CaretOrG,
}

impl Prefilter {
    pub(crate) fn new(source: &str) -> Self {
        let Some(branches) = Parser::new(source).pattern() else {
            return Self::default();
        };
        let literal = branches_requirement(&branches);
        let (required_ascii, any_of) = char_constraints(&branches);
        let mut sets: Vec<CharSet> = match branches.as_slice() {
            [only] => only.iter().filter_map(Item::char_set).collect(),
            _ => any_of.into_iter().collect(),
        };
        sets.retain(|cs| cs.is_useful() && (cs.ascii & required_ascii) == 0);
        sets.sort_by_key(|cs| cs.rank());
        sets.dedup();
        sets.truncate(MAX_SETS);
        let any_of = sets.into_boxed_slice();
        if branches.len() > 1 {
            return Self {
                required_ascii,
                any_of,
                literal,
                line_start: None,
            };
        }
        // The pattern parsed without a top-level alternative, so a leading
        // anchor group constrains every match.
        let line_start = [
            ("(^|\\G)", LineStart::CaretOrG),
            ("(?:^|\\G)", LineStart::CaretOrG),
            ("^", LineStart::Caret),
        ]
        .into_iter()
        .find_map(|(prefix, anchor)| {
            // A quantifier would make the anchor optional: `^?x`.
            let rest = source.strip_prefix(prefix)?;
            (!rest.starts_with(['?', '*', '+', '{'])).then_some(anchor)
        });
        Self {
            required_ascii,
            any_of,
            literal,
            line_start,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.required_ascii == 0
            && self.any_of.is_empty()
            && self.literal.is_none()
            && self.line_start.is_none()
    }

    /// False only when no match can start at or after `start` in `text`.
    pub(crate) fn may_match(
        &self,
        text: &str,
        line_mask: LineMask,
        start: usize,
        options: SearchOptions,
    ) -> bool {
        if (line_mask.ascii & self.required_ascii) != self.required_ascii {
            return false;
        }
        if self.any_of.iter().any(|cs| {
            !(cs.non_ascii && line_mask.has_non_ascii) && (line_mask.ascii & cs.ascii) == 0
        }) {
            return false;
        }
        if let Some(anchor) = self.line_start
            && start > 0
            && !(anchor == LineStart::CaretOrG
                && !options.contains(SearchOptions::NOT_BEGIN_POSITION))
        {
            // `^` holds after a newline that is not the last character. A
            // match at `p >= start` needs one at `p - 1`.
            let bytes = text.as_bytes();
            let end = bytes.len().saturating_sub(1);
            if start - 1 >= end || !bytes[start - 1..end].contains(&b'\n') {
                return false;
            }
        }
        match &self.literal {
            Some(any) => {
                if start == 0 && any.len() == 1 && any[0].len() == 1 && any[0].is_ascii() {
                    // Already checked by `required_ascii`.
                    return true;
                }
                text.get(start..)
                    .is_some_and(|rest| any.iter().any(|literal| rest.contains(&**literal)))
            }
            None => true,
        }
    }
}

impl Prefilter {
    /// No match starts at this position of `text` or after it: what a match needs
    /// is not there. Zero when no match can start at all.
    pub(crate) fn end_of_starts(&self, text: &str, line_mask: LineMask) -> usize {
        let every_anchor = SearchOptions::NONE;
        if !self.may_match(text, line_mask, 0, every_anchor) {
            return 0;
        }
        let mut end = usize::MAX;
        if let Some(any) = &self.literal {
            let last = any.iter().filter_map(|literal| text.rfind(&**literal)).max();
            end = last.map_or(0, |last| last + 1);
        }
        for cs in &self.any_of {
            if cs.non_ascii && line_mask.has_non_ascii {
                continue;
            }
            let last = text
                .bytes()
                .rposition(|byte| byte < 128 && cs.ascii >> byte & 1 == 1);
            end = end.min(last.map_or(0, |last| last + 1));
        }
        end
    }
}

/// At most this many sets are checked against a line.
const MAX_SETS: usize = 3;

/// At most this many alternatives are checked for their text; a long keyword
/// list costs more to check than the engine takes to reject it.
const MAX_ALTERNATIVES: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    Lit(char),
    /// Anything that is not one known character: literals on both sides of it
    /// need not be adjacent in the text.
    Break,
    /// One character from this set.
    CharSet(CharSet),
    /// One of these texts, from a group of alternatives.
    AnyOf(Box<[Box<str>]>),
    /// Character constraints distilled from a group with more than `MAX_ALTERNATIVES` branches.
    Group {
        required_ascii: u128,
        any_of: Option<CharSet>,
    },
}

impl Item {
    /// The set one of whose members every match has, if the item implies one.
    fn char_set(&self) -> Option<CharSet> {
        match self {
            Item::CharSet(cs) => Some(*cs),
            Item::AnyOf(any) => any_of_charset(any),
            Item::Group { any_of, .. } => *any_of,
            Item::Lit(_) | Item::Break => None,
        }
    }
}

fn any_of_charset(any: &[Box<str>]) -> Option<CharSet> {
    let mut cs = CharSet::default();
    for literal in any {
        let mut chars = literal.chars();
        let first = chars.next()?;
        if first.is_ascii() {
            cs.add_char(first);
        } else if let Some(ascii) = chars.find(char::is_ascii) {
            cs.add_char(ascii);
        } else {
            cs.non_ascii = true;
        }
    }
    cs.is_useful().then_some(cs)
}

fn branch_char_constraints(items: &[Item]) -> (u128, Option<CharSet>) {
    let mut required_ascii = 0u128;
    let mut best_any: Option<CharSet> = None;
    let mut consider = |cs: CharSet| {
        if !cs.is_useful() {
            return;
        }
        if best_any.is_none_or(|best| cs.rank() < best.rank()) {
            best_any = Some(cs);
        }
    };
    for item in items {
        match item {
            Item::Lit(c) if c.is_ascii() => {
                required_ascii |= 1u128 << (*c as u8);
            }
            Item::CharSet(cs) => consider(*cs),
            Item::AnyOf(any) => {
                if let Some(cs) = any_of_charset(any) {
                    consider(cs);
                }
            }
            Item::Group {
                required_ascii: g_req,
                any_of: g_any,
            } => {
                required_ascii |= *g_req;
                if let Some(cs) = *g_any {
                    consider(cs);
                }
            }
            Item::Lit(_) | Item::Break => {}
        }
    }
    if let Some(cs) = best_any
        && (cs.ascii & required_ascii) != 0
    {
        best_any = None;
    }
    (required_ascii, best_any)
}

fn char_constraints(branches: &[Vec<Item>]) -> (u128, Option<CharSet>) {
    let Some((first, rest)) = branches.split_first() else {
        return (0, None);
    };
    if rest.is_empty() {
        return branch_char_constraints(first);
    }
    let mut required_ascii = u128::MAX;
    let mut union_any = CharSet::default();
    let mut any_valid = true;
    for branch in branches {
        let (b_req, b_any) = branch_char_constraints(branch);
        required_ascii &= b_req;
        if !any_valid {
            continue;
        }
        if b_req != 0 {
            let bit = 1u128 << b_req.trailing_zeros();
            union_any.ascii |= bit;
        } else if let Some(cs) = b_any {
            union_any.union(cs);
        } else {
            any_valid = false;
        }
    }
    let any_of = (any_valid && union_any.is_useful() && (union_any.ascii & required_ascii) == 0)
        .then_some(union_any);
    (required_ascii, any_of)
}

/// The text one of which every match of the sequence contains: its longest
/// literal run, or a group's alternatives when it has no literal.
fn requirement(items: &[Item]) -> Option<Box<[Box<str>]>> {
    let mut best: Option<Box<[Box<str>]>> = None;
    let mut consider = |candidate: Box<[Box<str>]>| {
        let rank = |any: &[Box<str>]| {
            let shortest = any.iter().map(|literal| literal.len()).min().unwrap_or(0);
            (any.len(), std::cmp::Reverse(shortest))
        };
        if best
            .as_ref()
            .is_none_or(|best| rank(&candidate) < rank(best))
        {
            best = Some(candidate);
        }
    };
    let mut run = String::new();
    for item in items.iter().chain(std::iter::once(&Item::Break)) {
        match item {
            Item::Lit(c) => run.push(*c),
            Item::Break | Item::CharSet(_) | Item::Group { .. } | Item::AnyOf(_) => {
                if !run.is_empty() {
                    consider(Box::new([std::mem::take(&mut run).into_boxed_str()]));
                }
                if let Item::AnyOf(any) = item {
                    consider(any.clone());
                }
            }
        }
    }
    best
}

/// One of the alternatives matches, so one of their requirements holds.
fn branches_requirement(branches: &[Vec<Item>]) -> Option<Box<[Box<str>]>> {
    if let [only] = branches {
        return requirement(only);
    }
    let mut any: Vec<Box<str>> = Vec::new();
    for branch in branches {
        for literal in requirement(branch)? {
            if !any.contains(&literal) {
                any.push(literal);
            }
        }
    }
    (any.len() <= MAX_ALTERNATIVES).then(|| any.into_boxed_slice())
}

struct Parser<'s> {
    chars: std::iter::Peekable<std::str::Chars<'s>>,
    /// Inside `(?i)`: letters match other characters too.
    fold: bool,
    /// Inside `(?x)`: whitespace and comments are not part of the pattern.
    extended: bool,
}

const LETTERS: u128 = CharSet::range(b'A', b'Z', false).ascii | CharSet::range(b'a', b'z', false).ascii;

impl<'s> Parser<'s> {
    fn new(source: &'s str) -> Self {
        Self {
            chars: source.chars().peekable(),
            fold: false,
            extended: false,
        }
    }

    /// The items of each top-level alternative, or `None` when unsure.
    fn pattern(mut self) -> Option<Vec<Vec<Item>>> {
        let branches = self.sequence()?;
        if self.chars.next().is_some() {
            return None;
        }
        Some(branches)
    }

    /// Parses up to an unmatched `)` or the end. Returns the items that a
    /// match passes through, once for each alternative.
    fn sequence(&mut self) -> Option<Vec<Vec<Item>>> {
        let (fold, extended) = (self.fold, self.extended);
        self.leading_options();
        let branches = self.branches();
        (self.fold, self.extended) = (fold, extended);
        branches
    }

    /// `(?i)` and similar at the start of a group, which hold for all of it.
    /// Further into a group they also change how `|` binds: not analyzed.
    fn leading_options(&mut self) {
        let mut probe = self.chars.clone();
        if probe.next() != Some('(') || probe.next() != Some('?') {
            return;
        }
        let (mut fold, mut extended, mut on) = (self.fold, self.extended, true);
        for c in probe.by_ref() {
            match c {
                '-' => on = false,
                'i' => fold = on,
                'x' => extended = on,
                'm' => {}
                ')' => {
                    self.chars = probe;
                    (self.fold, self.extended) = (fold, extended);
                    return;
                }
                _ => return,
            }
        }
    }

    fn branches(&mut self) -> Option<Vec<Vec<Item>>> {
        let mut branches = Vec::new();
        let mut items = Vec::new();
        while let Some(&c) = self.chars.peek() {
            if self.extended {
                if c.is_ascii_whitespace() || c == '\x0b' {
                    self.chars.next();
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
            let atom: Vec<Item> = match c {
                ')' => break,
                '|' => {
                    self.chars.next();
                    branches.push(std::mem::take(&mut items));
                    continue;
                }
                '(' => {
                    self.chars.next();
                    self.group()?
                }
                '[' => {
                    self.chars.next();
                    vec![self.class()?]
                }
                '\\' => {
                    self.chars.next();
                    self.escape()?
                }
                '.' | '^' | '$' => {
                    self.chars.next();
                    vec![Item::Break]
                }
                // A quantifier with nothing to repeat: unusual, give up.
                '?' | '*' | '+' => return None,
                '{' => {
                    self.chars.next();
                    // Not a valid interval here; Oniguruma may read it as a
                    // literal or reject it. Either way it is not required text.
                    vec![Item::Break]
                }
                c => {
                    self.chars.next();
                    // Folding also relates ASCII letters to other characters.
                    let folds = self.fold && (c.is_ascii_alphabetic() || !c.is_ascii());
                    vec![if folds { Item::Break } else { Item::Lit(c) }]
                }
            };
            match self.quantifier()? {
                Quantifier::None => items.extend(atom),
                Quantifier::Optional => items.push(Item::Break),
                // `x{3,}` needs `xxx`: the copies are adjacent to each
                // other and the first to the text before it.
                Quantifier::Repeated(minimum) => {
                    for _ in 0..minimum.min(MAX_COPIES) {
                        items.extend(atom.iter().cloned());
                    }
                    items.push(Item::Break);
                }
            }
        }
        branches.push(items);
        Some(branches)
    }

    fn quantifier(&mut self) -> Option<Quantifier> {
        let mut result = Quantifier::None;
        loop {
            let mut interval_quantifier = false;
            let minimum = match self.chars.peek() {
                Some('?' | '*') => {
                    self.chars.next();
                    0
                }
                Some('+') => {
                    self.chars.next();
                    1
                }
                Some('{') => {
                    let mut probe = self.chars.clone();
                    probe.next();
                    let Some(minimum) = interval(&mut probe) else {
                        return Some(result);
                    };
                    self.chars = probe;
                    interval_quantifier = true;
                    minimum
                }
                _ => return Some(result),
            };
            result = match result {
                _ if minimum == 0 => Quantifier::Optional,
                Quantifier::Optional => Quantifier::Optional,
                Quantifier::None => Quantifier::Repeated(minimum),
                // `x{2}{3}`: at least one copy, counting no further.
                Quantifier::Repeated(_) => Quantifier::Repeated(1),
            };
            // A lazy or possessive suffix does not change what is required.
            // After an interval Oniguruma reads `?` and `+` as quantifiers
            // of their own (`x{2}?` is optional), which the loop handles.
            if !interval_quantifier && matches!(self.chars.peek(), Some('?' | '+')) {
                self.chars.next();
            }
        }
    }

    fn group(&mut self) -> Option<Vec<Item>> {
        enum Kind {
            Plain,
            Lookahead,
            Skipped,
        }
        let outer = (self.fold, self.extended);
        let kind = if self.chars.peek() == Some(&'?') {
            self.chars.next();
            match self.chars.next()? {
                ':' | '>' => Kind::Plain,
                '=' => Kind::Lookahead,
                '!' => Kind::Skipped,
                '<' => match self.chars.peek()? {
                    '=' | '!' => {
                        self.chars.next();
                        Kind::Skipped
                    }
                    _ => {
                        // Named group `(?<name>...)`.
                        for c in self.chars.by_ref() {
                            if c == '>' {
                                break;
                            }
                            if !(c.is_ascii_alphanumeric() || c == '_') {
                                return None;
                            }
                        }
                        Kind::Plain
                    }
                },
                // Option groups `(?im-x:...)`.
                c @ ('-' | 'i' | 'm' | 'x' | 'W' | 'D' | 'S' | 'P') => {
                    let mut on = c != '-';
                    match c {
                        'i' => self.fold = true,
                        'x' => self.extended = true,
                        _ => {}
                    }
                    loop {
                        match self.chars.next()? {
                            '-' => on = false,
                            ':' => break,
                            'i' => self.fold = on,
                            'x' => self.extended = on,
                            'm' | 'W' | 'D' | 'S' | 'P' => {}
                            _ => return None,
                        }
                    }
                    Kind::Plain
                }
                // Comments, conditionals and others.
                _ => return None,
            }
        } else {
            Kind::Plain
        };
        let mut branches = self.sequence()?;
        (self.fold, self.extended) = outer;
        if self.chars.next() != Some(')') {
            return None;
        }
        let inner = if branches.len() == 1 {
            branches.pop()?
        } else {
            match branches_requirement(&branches) {
                Some(any) => vec![Item::AnyOf(any)],
                None => {
                    let (required_ascii, any_of) = char_constraints(&branches);
                    if required_ascii != 0 || any_of.is_some() {
                        vec![Item::Group {
                            required_ascii,
                            any_of,
                        }]
                    } else {
                        vec![Item::Break]
                    }
                }
            }
        };
        Some(match kind {
            Kind::Plain => inner,
            // What a lookahead needs is at or after the match start, but
            // not next to the text around it.
            Kind::Lookahead => {
                let mut wrapped = vec![Item::Break];
                wrapped.extend(inner);
                wrapped.push(Item::Break);
                wrapped
            }
            Kind::Skipped => vec![Item::Break],
        })
    }

    fn class(&mut self) -> Option<Item> {
        let mut simple = true;
        let mut cs = CharSet::default();
        // A leading `^` negates the class; keep parsing balanced brackets safely.
        if self.chars.peek() == Some(&'^') {
            self.chars.next();
            simple = false;
        }
        // A leading `]` (after an optional `^`) is a literal member.
        let mut pending: Option<char> = None;
        if self.chars.peek() == Some(&']') {
            self.chars.next();
            if simple {
                pending = Some(']');
            }
        }
        while let Some(c) = self.chars.next() {
            if c == ']' {
                if simple {
                    if let Some(prev) = pending {
                        cs.add_char(prev);
                    }
                    let folds = self.fold && (cs.non_ascii || cs.ascii & LETTERS != 0);
                    if !cs.is_empty() && !folds {
                        return Some(Item::CharSet(cs));
                    }
                }
                return Some(Item::Break);
            }
            if c == '[' {
                // Nested class (POSIX `[:...:]` or Oniguruma intersection/union).
                self.class()?;
                simple = false;
                pending = None;
                continue;
            }
            if c == '&' && self.chars.peek() == Some(&'&') {
                simple = false;
                pending = None;
                continue;
            }
            if c == '-'
                && let Some(lo) = pending
                && self.chars.peek() != Some(&']')
            {
                pending = None;
                let hi = match self.chars.next()? {
                    '\\' => self.class_escape_char(&mut cs, &mut simple)?,
                    ch if ch == '[' => {
                        self.class()?;
                        simple = false;
                        None
                    }
                    ch => Some(ch),
                };
                if simple {
                    if let Some(hi) = hi
                        && lo.is_ascii()
                        && hi.is_ascii()
                        && lo <= hi
                    {
                        cs.union(CharSet::range(lo as u8, hi as u8, false));
                    } else {
                        simple = false;
                    }
                }
                continue;
            }
            if let Some(prev) = pending.take()
                && simple
            {
                cs.add_char(prev);
            }
            if c == '\\' {
                pending = self.class_escape_char(&mut cs, &mut simple)?;
            } else {
                pending = Some(c);
            }
        }
        None
    }

    fn class_escape_char(&mut self, cs: &mut CharSet, simple: &mut bool) -> Option<Option<char>> {
        let c = self.chars.next()?;
        if !c.is_ascii_alphanumeric() {
            return Some(if c.is_ascii() {
                Some(c)
            } else {
                *simple = false;
                None
            });
        }
        match c {
            't' => Some(Some('\t')),
            'n' => Some(Some('\n')),
            'r' => Some(Some('\r')),
            'f' => Some(Some('\x0c')),
            'v' => Some(Some('\x0b')),
            'a' => Some(Some('\x07')),
            'e' => Some(Some('\x1b')),
            'd' => {
                cs.union(CharSet::ASCII_DIGITS);
                Some(None)
            }
            'w' => {
                cs.union(CharSet::ASCII_WORD);
                Some(None)
            }
            's' => {
                cs.union(CharSet::ASCII_SPACE);
                Some(None)
            }
            _ => {
                *simple = false;
                Some(None)
            }
        }
    }

    fn escape(&mut self) -> Option<Vec<Item>> {
        let c = self.chars.next()?;
        if !c.is_ascii_alphanumeric() {
            return Some(vec![if c.is_ascii() {
                Item::Lit(c)
            } else {
                Item::Break
            }]);
        }
        match c {
            'd' => Some(vec![Item::CharSet(CharSet::ASCII_DIGITS)]),
            'w' => Some(vec![Item::CharSet(CharSet::ASCII_WORD)]),
            's' => Some(vec![Item::CharSet(CharSet::ASCII_SPACE)]),
            // Classes, assertions and single control characters.
            'b' | 'B' | 'D' | 'W' | 'S' | 'h' | 'H' | 'A' | 'z' | 'Z' | 'G'
            | 'n' | 't' | 'r' | 'f' | 'v' | 'a' | 'e' | 'R' | 'X' | 'K' | 'O' | 'N' | 'y' | 'Y' => {
                Some(vec![Item::Break])
            }
            // A named backreference or a call: some text, or none.
            'k' | 'g' => {
                if self.chars.next()? != '<' {
                    return None;
                }
                while self.chars.next()? != '>' {}
                Some(vec![Item::Break])
            }
            'p' | 'P' => {
                if self.chars.next()? != '{' {
                    return None;
                }
                while self.chars.next()? != '}' {}
                Some(vec![Item::Break])
            }
            '1'..='9' if !self.chars.peek().is_some_and(char::is_ascii_digit) => {
                Some(vec![Item::Break])
            }
            // Code points and others: not analyzed.
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quantifier {
    None,
    Optional,
    /// At least this many copies, one or more.
    Repeated(usize),
}

/// Copies of a repeated atom that count toward a literal.
const MAX_COPIES: usize = 4;

/// Parses the rest of `{n}`, `{n,}`, `{n,m}` or `{,m}` and returns its minimum.
fn interval(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<usize> {
    let mut minimum = String::new();
    while let Some(c) = chars.peek().copied().filter(char::is_ascii_digit) {
        minimum.push(c);
        chars.next();
    }
    let mut maximum = String::new();
    let comma = chars.peek() == Some(&',');
    if comma {
        chars.next();
        while let Some(c) = chars.peek().copied().filter(char::is_ascii_digit) {
            maximum.push(c);
            chars.next();
        }
    }
    if chars.next() != Some('}') || (minimum.is_empty() && (!comma || maximum.is_empty())) {
        return None;
    }
    // `{1,0}` swaps its bounds and turns possessive: the copy is optional.
    let minimum: usize = minimum.parse().unwrap_or(0);
    Some(minimum.min(maximum.parse().unwrap_or(minimum)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regex::raw::{Regex, Region, Search};

    fn literal(source: &str) -> Option<String> {
        let any = Prefilter::new(source).literal?;
        Some(any.join("|"))
    }

    #[test]
    fn markdown_fences_only_start_lines() {
        let filter = Prefilter::new(r"(^|\G)(\s*)(`{3,}|~{3,})\s*(?i:(nix)(\s+[^`~]*)?$)");
        assert_eq!(filter.line_start, Some(LineStart::CaretOrG));
        let inactive = SearchOptions::NOT_BEGIN_POSITION;
        assert!(!filter.may_match("text ```nix\n", LineMask::of("text ```nix\n"), 4, inactive));
        assert!(filter.may_match("text ```nix\n", LineMask::of("text ```nix\n"), 4, SearchOptions::NONE));
        assert!(filter.may_match("```nix\n", LineMask::of("```nix\n"), 0, inactive));
    }

    #[test]
    fn finds_required_text_only_where_certain() {
        assert_eq!(
            literal(r"((?:r#(?!crate|[Ss]elf|super))?[0-9A-Z_a-z]+)(?=::<.*>\()").as_deref(),
            Some("::<")
        );
        assert_eq!(
            literal(r"\b(abstract|static)\b").as_deref(),
            Some("abstract|static")
        );
        assert_eq!(literal(r"\b(a|b|c|d|e|f|g)\b"), None);
        assert_eq!(literal(r"(a|)x").as_deref(), Some("x"));
        assert_eq!(literal(r"(a|)"), None);
        assert_eq!(literal(r"(?:ab|cd)+e(fg|hi)").as_deref(), Some("e"));
        assert_eq!(literal(r"(?:ab|cd)+(fg|hi)").as_deref(), Some("ab|cd"));
        assert_eq!(literal(r"(?=x|y)").as_deref(), Some("x|y"));
        assert_eq!(literal(r"(?!x|y)z").as_deref(), Some("z"));
        assert_eq!(literal(r"(?i:a|b)"), None);
        assert_eq!(literal(r"a(?:bc)d").as_deref(), Some("abcd"));
        assert_eq!(literal(r"ab?c").as_deref(), Some("a"));
        assert_eq!(literal(r"x(?:yz)?w").as_deref(), Some("x"));
        assert_eq!(literal(r"(?i:select)"), None);
        assert_eq!(literal(r"\x41bc"), None);
        assert_eq!(literal(r"(?<!foo)bar").as_deref(), Some("bar"));
        assert_eq!(literal(r"é?x").as_deref(), Some("x"));
        assert_eq!(literal(r"ab{0,2}c").as_deref(), Some("a"));
        assert_eq!(literal(r"x(?i:abc)yz").as_deref(), Some("yz"));
        assert_eq!(literal(r"(?i)abc"), None);
        assert_eq!(literal(r"(?i)(sql)(`)").as_deref(), Some("`"));
        assert_eq!(literal("(?x) a # x\n b").as_deref(), Some("ab"));
        assert_eq!(literal(r"a|b").as_deref(), Some("a|b"));
        assert_eq!(literal(r"a|b*"), None);
        assert_eq!(literal(r"(foo)+bar").as_deref(), Some("foo"));
        assert_eq!(literal(r"a`{3,}b").as_deref(), Some("a```"));
        assert_eq!(literal(r"x{2}{3}").as_deref(), Some("x"));
        assert_eq!(literal(r"(?:ab){2}c").as_deref(), Some("abab"));
        assert_eq!(literal(r"-{9}").as_deref(), Some("----"));
        assert_eq!(literal(r"(`{3,}|~{3,})").as_deref(), Some("```|~~~"));
    }

    /// Compares every rejection with the engine itself.
    #[test]
    fn never_rejects_what_the_engine_matches() {
        let patterns = [
            r"((?:r#(?!crate|[Ss]elf|super))?[0-9A-Z_a-z]+)(?=::<.*>\()",
            r"(^|\G)(\s*)(`{3,}|~{3,})\s*(?i:(nix)(\s+[^`~]*)?$)",
            r"^\s*((#)\s*if)\b",
            r"^",
            r"(?:^|\G)x",
            r"^?x",
            r"(^|\G)*x",
            r"^{0,1}x",
            r"(?:^|\G)?x",
            r"ab?c",
            r"ab{0,2}c",
            r"a(?=bc)",
            r"(?<=:)\w+",
            r"\.\.\.",
            r"(foo)+bar",
            r"[\]x]::",
            r"\{\{",
            r"a{,2}b",
            r"é?x",
            r"\b(abstract|static)\b",
            r"(a|)x",
            r"(?:ab|cd)+(fg|hi)",
            r"(?=x|y)",
            r"a|b",
            r"^a|b",
            r"(^|x)y",
            r"(`{3,}|~{3,})",
            r"a`{3,}b",
            r"x{2}{3}",
            r"(?:ab){2}c",
            r"x{2,3}?y",
            r"x{2}?y",
            r"x{2}+y",
            r"x{2,}?y",
            r"x{2}*y",
            r"(?:a|b){2}c",
            r"[0-9]+",
            r"[A-Z][a-z]+",
            r"[+\-*/%&|^!~<>=]",
            r"[^a-z]+",
            r"\d+",
            r"\w+",
            r"\s+",
            r"(\+=|-=|\*=|/=|%=|&=|\|=|\^=)",
            r"\b(alpha|beta|gamma|delta|epsilon|zeta|eta|theta)\b",
            r"[]-a]",
            r"(?i)ss|x`",
            r"(?i:s+)[+]",
            r"(?i)[k`]\d",
            r"(?x) a # b )
               b | c \  ",
            r"x(?i)y|z",
            r"(?-i:a)b",
            r"x{1,0}y",
            r"(a)\1?\g<1>c",
            r"\p{L}\p{^L}x",
            r"[(,]\s*[a-z]\w*[+=]",
        ];
        let texts = [
            "",
            "\n",
            "x\n",
            "ab\n",
            "ac\n",
            "abbc\n",
            "abbbc\n",
            "abc\n",
            "bc\n",
            "foo::<T>(\n",
            "#if x\n",
            "  ```nix\n",
            "a\nx\n",
            ":word\n",
            "...\n",
            "foofoobar\n",
            "]::\n",
            "{{\n",
            "b\n",
            "aab\n",
            "éx\n",
            "x::<>(\n",
            "a```b\n",
            "a``b\n",
            "xxxxxx\n",
            "xxy\n",
            "xxxy\n",
            "ababc\n",
            "abc\n",
            "bac\n",
            "ab\r\nx\r\n",
            "static\n",
            "abstract x\n",
            "cdhi\n",
            "y\n",
            "```\n",
            "~~~\n",
            "\r\n",
            " x\n",
            "\nx",
            "a\n\nx\n",
            "123\n",
            "Abc\n",
            "foo + bar\n",
            "a += b\n",
            "theta\n",
            "λ\n",
            "١\n",
            "_\n",
            "^\n",
            "----\n",
            "hello world\n",
            "ß s+ ſ+ K1 X`\n",
            "(q=, z+ c \n",
        ];
        let mut region = Region::new();
        for pattern in patterns {
            // Oniguruma refuses some, such as `^?x`; nothing to compare then.
            let Ok(regex) = Regex::new(pattern) else {
                continue;
            };
            let filter = Prefilter::new(pattern);
            for text in texts {
                let mask = LineMask::of(text);
                for start in 0..=text.len() {
                    if !text.is_char_boundary(start) {
                        continue;
                    }
                    for options in [
                        SearchOptions::NONE,
                        SearchOptions::NOT_BEGIN_POSITION,
                        SearchOptions::NOT_BEGIN_STRING,
                        SearchOptions::NOT_BEGIN_STRING.union(SearchOptions::NOT_BEGIN_POSITION),
                    ] {
                        let found = matches!(
                            regex.search(text, start, options.bits(), &mut region),
                            Search::Found
                        );
                        assert!(
                            !found || filter.may_match(text, mask, start, options),
                            "{pattern:?} matches {text:?} from {start} with {options:?}"
                        );
                        let at = region.pos(0).map_or(0, |(at, _)| at);
                        assert!(
                            !found || at < filter.end_of_starts(text, mask),
                            "{pattern:?} matches {text:?} at {at}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn charset_and_multi_branch_prefilters_reject_impossible_lines() {
        let digits = Prefilter::new(r"[0-9]+");
        assert!(!digits.may_match("let foo = bar;\n", LineMask::of("let foo = bar;\n"), 0, SearchOptions::NONE));
        assert!(digits.may_match("let foo = 42;\n", LineMask::of("let foo = 42;\n"), 0, SearchOptions::NONE));

        let upper = Prefilter::new(r"[A-Z][a-z_]+");
        assert!(!upper.may_match("let foo = bar;\n", LineMask::of("let foo = bar;\n"), 0, SearchOptions::NONE));
        assert!(upper.may_match("let foo = Bar;\n", LineMask::of("let foo = Bar;\n"), 0, SearchOptions::NONE));

        let ops = Prefilter::new(r"[+\-*/%&|^!~<>=]");
        assert!(!ops.may_match("foo(bar);\n", LineMask::of("foo(bar);\n"), 0, SearchOptions::NONE));
        assert!(ops.may_match("foo = bar;\n", LineMask::of("foo = bar;\n"), 0, SearchOptions::NONE));

        let negated = Prefilter::new(r"[^a-z]+");
        assert!(negated.may_match("abc\n", LineMask::of("abc\n"), 0, SearchOptions::NONE));

        let d = Prefilter::new(r"\d+");
        assert!(!d.may_match("abc\n", LineMask::of("abc\n"), 0, SearchOptions::NONE));
        assert!(d.may_match("abc١\n", LineMask::of("abc١\n"), 0, SearchOptions::NONE));

        let w = Prefilter::new(r"\w+");
        assert!(!w.may_match("   ();\n", LineMask::of("   ();\n"), 0, SearchOptions::NONE));
        assert!(w.may_match("   λ();\n", LineMask::of("   λ();\n"), 0, SearchOptions::NONE));

        let s = Prefilter::new(r"[ \t]+");
        assert!(!s.may_match("abc\n", LineMask::of("abc\n"), 0, SearchOptions::NONE));
        assert!(s.may_match("a b\n", LineMask::of("a b\n"), 0, SearchOptions::NONE));

        let compound = Prefilter::new(r"(\+=|-=|\*=|/=|%=|&=|\|=|\^=)");
        assert!(!compound.may_match("a + b;\n", LineMask::of("a + b;\n"), 0, SearchOptions::NONE));
        assert!(compound.may_match("a += b;\n", LineMask::of("a += b;\n"), 0, SearchOptions::NONE));

        let keywords = Prefilter::new(
            r"\b(alpha|beta|gamma|delta|epsilon|zeta|eta|theta|iota|kappa|lambda|mu|nu|xi|omicron|pi|rho|sigma|tau|upsilon)\b",
        );
        assert!(!keywords.may_match("1234567890\n", LineMask::of("1234567890\n"), 0, SearchOptions::NONE));
        assert!(keywords.may_match("alpha\n", LineMask::of("alpha\n"), 0, SearchOptions::NONE));

        let ci = Prefilter::new(r"(?i:foo)");
        assert!(ci.may_match("BAR\n", LineMask::of("BAR\n"), 0, SearchOptions::NONE));
    }
}
