//! Stateful native TextMate tokenization. A checkpoint owns its session: scope
//! IDs must never be interpreted by a different session after a worker resumes.
use crate::textmate::{Style, Syntax, Theme};
use rustc_hash::FxHashMap;
use std::sync::{Arc, Mutex, MutexGuard};

struct Shared {
    session: irosashi::Session,
    theme: Theme,
    styles: FxHashMap<irosashi::ScopeListId, (Style, bool)>,
    initial: irosashi::StateStack,
    blank_transitions: Vec<(irosashi::StateStack, irosashi::StateStack)>,
    transitions: FxHashMap<Box<str>, Transition>,
    transition_bytes: usize,
}

// Scope IDs are session-local. Even identical source text can have different
// meanings inside a comment, a raw string or an embedded language.
struct Transition {
    before: irosashi::StateStack,
    after: irosashi::StateStack,
    tokens: Option<Arc<[irosashi::Token]>>,
}

impl Transition {
    fn token_bytes(&self) -> usize {
        self.tokens.as_deref().map_or(0, std::mem::size_of_val)
    }
}

impl Shared {
    fn tokenize(
        &mut self,
        text: &str,
        stack: &mut irosashi::StateStack,
        first: bool,
        retain: bool,
    ) -> Option<Arc<[irosashi::Token]>> {
        const MAX_BLANK_ENTRIES: usize = 16;
        const MAX_ENTRIES: usize = 2048;
        const MAX_BYTES: usize = 256 * 1024;
        const MAX_OFFSCREEN_CACHE_LEN: usize = 160;
        let options = irosashi::TokenizeOptions {
            max_line_length: Some(crate::highlight::MAX_SYNTAX_LINE_CHARS * 4),
        };
        if !first && text.is_empty() {
            if let Some((_, after)) = self
                .blank_transitions
                .iter()
                .find(|(before, _)| before == stack)
            {
                *stack = after.clone();
                return retain.then(|| Arc::from([]));
            }
            let after = self.session.advance_line("", stack, false, options);
            if self.blank_transitions.len() < MAX_BLANK_ENTRIES
                && stack.depth() <= 16
                && after.depth() <= 16
            {
                self.blank_transitions.push((stack.clone(), after.clone()));
            }
            *stack = after;
            return retain.then(|| Arc::from([]));
        }
        // Avoid retaining arbitrarily deep stacks and large generated lines.
        let cacheable = !first && text.len() <= 4096 && stack.depth() <= 16;
        if cacheable
            && let Some(cached) = self.transitions.get(text)
            && cached.before == *stack
            && (!retain || cached.tokens.is_some())
        {
            *stack = cached.after.clone();
            return if retain { cached.tokens.clone() } else { None };
        }

        let (after, tokens) = if retain {
            let parsed = self.session.tokenize_line(text, stack, first, options);
            (parsed.state, Some(Arc::from(parsed.tokens)))
        } else {
            (self.session.advance_line(text, stack, first, options), None)
        };
        if cacheable
            && after.depth() <= 16
            && (retain || text.len() <= MAX_OFFSCREEN_CACHE_LEN)
        {
            let transition = Transition {
                before: stack.clone(),
                after: after.clone(),
                tokens: tokens.clone(),
            };
            let bytes = text.len() + transition.token_bytes();
            if self.transitions.len() >= MAX_ENTRIES || self.transition_bytes + bytes > MAX_BYTES {
                self.transitions.clear();
                self.transition_bytes = 0;
            }
            if bytes <= MAX_BYTES {
                if let Some(old) = self.transitions.insert(text.into(), transition) {
                    self.transition_bytes -= text.len() + old.token_bytes();
                }
                self.transition_bytes += bytes;
            }
        }
        *stack = after;
        tokens
    }

    fn render_tokens<'t>(
        &mut self,
        text: &'t str,
        bare: &str,
        tokens: &[irosashi::Token],
        comments: &mut Vec<(usize, usize)>,
    ) -> Vec<(Style, &'t str)> {
        let mut spans = Vec::with_capacity(tokens.len());
        let mut column = 0;
        for (index, token) in tokens.iter().enumerate() {
            let (style, comment) = if let Some(style) = self.styles.get(&token.scopes) {
                *style
            } else {
                let scopes = self.session.scope_names(token.scopes);
                let style = self.theme.matcher.style(
                    &scopes,
                    Style {
                        foreground: self.theme.foreground,
                        background: self.theme.background,
                        ..Style::default()
                    },
                );
                let comment = scopes
                    .iter()
                    .any(|scope| *scope == "comment" || scope.starts_with("comment."));
                self.styles.insert(token.scopes, (style, comment));
                (style, comment)
            };
            let end = if index + 1 == tokens.len() {
                text.len()
            } else {
                token.end.min(bare.len())
            };
            let start = token.start.min(end);
            let part = &text[start..end];
            let next = column + part.chars().count();
            if comment && next > column {
                if let Some((_, previous)) = comments.last_mut().filter(|(_, end)| *end == column) {
                    *previous = next;
                } else {
                    comments.push((column, next));
                }
            }
            column = next;
            spans.push((style, part));
        }
        if spans.is_empty() {
            spans.push((
                Style {
                    foreground: self.theme.foreground,
                    background: self.theme.background,
                    ..Style::default()
                },
                text,
            ));
        }
        spans
    }
}

pub(crate) struct LockedState<'a> {
    shared_arc: &'a Arc<Mutex<Shared>>,
    guard: MutexGuard<'a, Shared>,
    stack: &'a mut irosashi::StateStack,
    first: &'a mut bool,
}

impl LockedState<'_> {
    pub(crate) fn advance_bare(&mut self, bare: &str) {
        self.guard.tokenize(bare, self.stack, *self.first, false);
        *self.first = false;
    }

    pub(crate) fn line<'t>(
        &mut self,
        text: &'t str,
        retain: bool,
        comments: &mut Vec<(usize, usize)>,
    ) -> Vec<(Style, &'t str)> {
        let bare = text.trim_end_matches(['\n', '\r']);
        let tokens = self.guard.tokenize(bare, self.stack, *self.first, retain);
        *self.first = false;
        let Some(tokens) = tokens else {
            return Vec::new();
        };
        self.guard.render_tokens(text, bare, &tokens, comments)
    }

    pub(crate) fn reset_to_initial(&mut self) {
        *self.stack = self.guard.initial.clone();
        *self.first = true;
    }

    pub(crate) fn checkpoint(&self) -> State {
        State {
            shared: Arc::clone(self.shared_arc),
            stack: self.stack.clone(),
            first: *self.first,
        }
    }

    pub(crate) fn matches(&self, other: &State) -> bool {
        Arc::ptr_eq(self.shared_arc, &other.shared)
            && *self.first == other.first
            && *self.stack == other.stack
    }

    pub(crate) fn set_from(&mut self, other: &State) {
        debug_assert!(Arc::ptr_eq(self.shared_arc, &other.shared));
        *self.stack = other.stack.clone();
        *self.first = other.first;
    }
}

#[derive(Clone)]
pub(crate) struct State {
    shared: Arc<Mutex<Shared>>,
    stack: irosashi::StateStack,
    first: bool,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextMateState")
            .field("depth", &self.stack.depth())
            .field("first", &self.first)
            .finish()
    }
}
impl PartialEq for State {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
            && self.first == other.first
            && self.stack == other.stack
    }
}
impl Eq for State {}

impl State {
    pub(crate) fn new(syntax: &Syntax, theme: &Theme) -> Self {
        let session = syntax.engine.session(&syntax.id).unwrap_or_else(|_| {
            syntax
                .engine
                .session("vtcode-plain-text")
                .expect("validated Plain Text grammar")
        });
        let stack = session.initial_state();
        Self {
            shared: Arc::new(Mutex::new(Shared {
                session,
                theme: theme.clone(),
                initial: stack.clone(),
                blank_transitions: Vec::new(),
                styles: FxHashMap::default(),
                transitions: FxHashMap::default(),
                transition_bytes: 0,
            })),
            stack,
            first: true,
        }
    }

    pub(crate) fn initial(&self) -> Self {
        let stack = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .initial
            .clone();
        Self {
            shared: Arc::clone(&self.shared),
            stack,
            first: true,
        }
    }

    pub(crate) fn lock(&mut self) -> LockedState<'_> {
        let guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        LockedState {
            shared_arc: &self.shared,
            guard,
            stack: &mut self.stack,
            first: &mut self.first,
        }
    }

    pub(crate) fn line<'t>(
        &mut self,
        text: &'t str,
        retain: bool,
        comments: &mut Vec<(usize, usize)>,
    ) -> Vec<(Style, &'t str)> {
        self.lock().line(text, retain, comments)
    }
}

/// The same incremental engine is used by Markdown fences and command previews.
pub(crate) struct HighlightLines {
    state: State,
}
impl HighlightLines {
    pub(crate) fn new(syntax: &Syntax, theme: &Theme) -> Self {
        Self {
            state: State::new(syntax, theme),
        }
    }
    pub(crate) fn highlight_line<'a>(&mut self, text: &'a str) -> Vec<(Style, &'a str)> {
        self.state.line(text, true, &mut Vec::new())
    }
}
