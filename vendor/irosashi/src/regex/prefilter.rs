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

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Prefilter {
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
        if branches.len() > 1 {
            return Self {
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
            literal,
            line_start,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.literal.is_none() && self.line_start.is_none()
    }

    /// False only when no match can start at or after `start` in `text`.
    pub(crate) fn may_match(&self, text: &str, start: usize, options: SearchOptions) -> bool {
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
            Some(any) => text
                .get(start..)
                .is_some_and(|rest| any.iter().any(|literal| rest.contains(&**literal))),
            None => true,
        }
    }
}

/// At most this many alternatives are checked for their text; a long keyword
/// list costs more to check than the engine takes to reject it.
const MAX_ALTERNATIVES: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    Lit(char),
    /// Anything that is not one known character: literals on both sides of it
    /// need not be adjacent in the text.
    Break,
    /// One of these texts, from a group of alternatives.
    AnyOf(Box<[Box<str>]>),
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
            Item::Break | Item::AnyOf(_) => {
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
}

impl<'s> Parser<'s> {
    fn new(source: &'s str) -> Self {
        Self {
            chars: source.chars().peekable(),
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
        let mut branches = Vec::new();
        let mut items = Vec::new();
        while let Some(&c) = self.chars.peek() {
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
                    self.class()?;
                    vec![Item::Break]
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
                    vec![Item::Lit(c)]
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
                // Option groups `(?im-x:...)`. Case folding hides literals;
                // extended syntax and `(?i)` for the rest are not analyzed.
                c @ ('-' | 'i' | 'm' | 'x' | 'W' | 'D' | 'S' | 'P') => {
                    let mut turning_off = c == '-';
                    let mut folds = c == 'i';
                    if c == 'x' {
                        return None;
                    }
                    loop {
                        match self.chars.next()? {
                            '-' => turning_off = true,
                            ':' => break,
                            'x' if !turning_off => return None,
                            'i' => folds |= !turning_off,
                            'm' | 'x' | 'W' | 'D' | 'S' | 'P' => {}
                            _ => return None,
                        }
                    }
                    if folds { Kind::Skipped } else { Kind::Plain }
                }
                // Case folding, comments, conditionals and others.
                _ => return None,
            }
        } else {
            Kind::Plain
        };
        let mut branches = self.sequence()?;
        if self.chars.next() != Some(')') {
            return None;
        }
        let inner = if branches.len() == 1 {
            branches.pop()?
        } else {
            match branches_requirement(&branches) {
                Some(any) => vec![Item::AnyOf(any)],
                None => vec![Item::Break],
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

    fn class(&mut self) -> Option<()> {
        // A leading `]` (after an optional `^`) is a literal member.
        if self.chars.peek() == Some(&'^') {
            self.chars.next();
        }
        if self.chars.peek() == Some(&']') {
            self.chars.next();
        }
        while let Some(c) = self.chars.next() {
            match c {
                ']' => return Some(()),
                '\\' => {
                    self.chars.next()?;
                }
                '[' => self.class()?,
                _ => {}
            }
        }
        None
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
            // Classes, assertions and single control characters.
            'b' | 'B' | 'd' | 'D' | 'w' | 'W' | 's' | 'S' | 'h' | 'H' | 'A' | 'z' | 'Z' | 'G'
            | 'n' | 't' | 'r' | 'f' | 'v' | 'a' | 'e' | 'R' | 'X' | 'K' | 'O' | 'N' | 'y' | 'Y' => {
                Some(vec![Item::Break])
            }
            // Code points, properties, backreferences, calls: not analyzed.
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
    Some(minimum.parse().unwrap_or(0))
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
        assert!(!filter.may_match("text ```nix\n", 4, inactive));
        assert!(filter.may_match("text ```nix\n", 4, SearchOptions::NONE));
        assert!(filter.may_match("```nix\n", 0, inactive));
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
        ];
        let mut region = Region::new();
        for pattern in patterns {
            // Oniguruma refuses some, such as `^?x`; nothing to compare then.
            let Ok(regex) = Regex::new(pattern) else {
                continue;
            };
            let filter = Prefilter::new(pattern);
            for text in texts {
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
                            !found || filter.may_match(text, start, options),
                            "{pattern:?} matches {text:?} from {start} with {options:?}"
                        );
                    }
                }
            }
        }
    }
}
