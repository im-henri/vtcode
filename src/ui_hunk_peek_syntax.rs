//! Syntax colors for the preview, in the same language as its editor.
//!
//! The rows hold both whole versions of the file, so each version is parsed
//! from its start. Comments, strings and embedded languages that begin above
//! the visible rows then look as they do in the editor. Workers parse bounded
//! slices and resume from checkpoints, so a distant change never blocks the UI.
use super::*;
use crate::{
    background::{BackgroundResult, CancellationToken},
    highlight::{
        FragmentHighlighter, HighlightSpans, MAX_SYNTAX_DETECTION_CHARS, MAX_SYNTAX_LINE_CHARS,
        select_syntax, select_theme,
    },
    textmate_backend::State,
};
use std::{collections::BTreeMap, path::PathBuf};

const CHECKPOINT_ROWS: usize = 256;
/// Every slice starts and ends at a checkpoint unless it reaches its window.
pub(super) const SLICE_ROWS: usize = CHECKPOINT_ROWS * 8;
const MARGIN_ROWS: usize = 25;

/// Everything that decides the colors. Any change restarts highlighting.
#[derive(Clone, PartialEq, Eq)]
struct Context {
    path: Option<PathBuf>,
    language: Option<String>,
    theme: String,
    theme_loaded: bool,
    generation: u64,
}

/// `old` exists only while the two versions parse differently.
#[derive(Clone)]
struct Parsers {
    new: State,
    old: Option<State>,
}

impl Parsers {
    /// `text` is `None` for a line that is too long to parse. Like the editor,
    /// continue below it from a fresh state.
    fn line(&mut self, kind: char, text: Option<&str>, retain: bool) -> HighlightSpans {
        fn parse(state: &mut State, text: Option<&str>, retain: bool) -> HighlightSpans {
            let Some(text) = text else {
                *state = state.initial();
                return Vec::new();
            };
            state
                .line(text, retain, &mut Vec::new())
                .into_iter()
                .map(|(style, text)| (style, text.to_owned()))
                .collect()
        }
        if kind != ' ' {
            let old = self.old.get_or_insert_with(|| self.new.clone());
            let state = if kind == '-' { old } else { &mut self.new };
            return parse(state, text, retain);
        }
        if self.old.as_ref() == Some(&self.new) {
            self.old = None;
        }
        if let Some(old) = &mut self.old {
            parse(old, text, false);
        }
        parse(&mut self.new, text, retain)
    }
}

#[derive(Default)]
pub(super) struct Syntax {
    context: Option<Context>,
    /// Colors single rows until a worker has parsed the lines above them.
    provisional: Option<FragmentHighlighter>,
    checkpoints: BTreeMap<usize, Parsers>,
    request: u64,
    job: Option<CancellationToken>,
}

impl Syntax {
    fn restart(&mut self, context: Context) {
        if let Some(job) = self.job.take() {
            job.cancel();
        }
        self.context = Some(context);
        self.provisional = None;
        self.checkpoints.clear();
        self.request += 1;
    }

    #[cfg(test)]
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }
}

impl Drop for Syntax {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancel();
        }
    }
}

pub(crate) struct Colored {
    popup: u64,
    request: u64,
    checkpoints: Vec<(usize, Parsers)>,
    rows: Vec<(usize, HighlightSpans)>,
}

fn limited(text: &str, chars: usize) -> &str {
    if text.len() <= chars {
        return text;
    }
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

/// The first line of the version without `skip` rows, to detect its language.
fn first_line(rows: &[PeekRow], skip: char) -> String {
    rows.iter()
        .find(|row| row.kind != skip)
        .or(rows.first())
        .map_or("", |row| limited(&row.text, MAX_SYNTAX_DETECTION_CHARS))
        .to_owned()
}

/// Color the visible rows now, and have a worker parse them properly.
pub(super) fn refresh(app: &mut App) {
    let Some(layout) = app.hunk_peek.as_ref().and_then(|peek| peek.layout) else {
        return;
    };
    let (path, language) = app.hunk_preview_language();
    let (syntaxes, themes) = app.highlighter.shared_sets();
    let context = Context {
        path,
        language,
        theme: app.syntax_theme.clone(),
        theme_loaded: themes.themes.contains_key(&app.syntax_theme),
        generation: app.highlighter.registry_generation(),
    };
    let popup = app.hunk_popup_generation;
    let Some(peek) = &mut app.hunk_peek else {
        return;
    };
    if peek.syntax.context.as_ref() != Some(&context) {
        if peek.syntax.context.is_some() {
            for row in &mut peek.rows {
                row.highlighted.clear();
                row.parsed = false;
            }
        }
        peek.syntax.restart(context.clone());
    }
    let count = peek.rows.len();
    let end = (peek.scroll + usize::from(layout.body.height)).min(count);
    let visible = peek.scroll.min(end)..end;
    if peek.rows[visible.clone()].iter().all(|row| row.parsed) {
        return;
    }
    let provisional = peek.syntax.provisional.get_or_insert_with(|| {
        FragmentHighlighter::new(
            &first_line(&peek.rows, '-'),
            context.path.as_deref(),
            context.language.as_deref(),
            &context.theme,
            &syntaxes,
            &themes,
        )
    });
    for row in &mut peek.rows[visible.clone()] {
        if !row.parsed
            && row.highlighted.is_empty()
            && !row.text.is_empty()
            && row.text.len() <= MAX_SYNTAX_LINE_CHARS
        {
            row.highlighted = provisional.highlight_line(&row.text);
        }
    }
    if peek.syntax.job.is_some() {
        return;
    }

    let window = visible.start.saturating_sub(MARGIN_ROWS)..(visible.end + MARGIN_ROWS).min(count);
    let checkpoint = peek.syntax.checkpoints.range(..=window.start).next_back();
    let (start, parsers) =
        checkpoint.map_or((0, None), |(&row, parsers)| (row, Some(parsers.clone())));
    let first_lines = ['-', '+'].map(|skip| first_line(&peek.rows, skip));
    // Copy only this slice. Lines too long to parse carry no text.
    let slice: Vec<_> = peek.rows[start..window.end.min(start + SLICE_ROWS)]
        .iter()
        .map(|row| {
            let whole = limited(&row.text, MAX_SYNTAX_LINE_CHARS).len() == row.text.len();
            (row.kind, whole.then(|| row.text.clone()))
        })
        .collect();
    let request = peek.syntax.request;
    let sender = app.background.sender.clone();
    let activity = app
        .background
        .activity
        .start("Highlighting preview", context.path.as_deref());
    let job = app.background.submit_interactive(move |cancel| {
        let _activity = activity.cancellable(cancel.clone()).running();
        let parsers = parsers.or_else(|| {
            let theme = select_theme(&themes, &context.theme)?;
            let [new, old] = first_lines.each_ref().map(|line| {
                let (path, language) = (context.path.as_deref(), context.language.as_deref());
                select_syntax(&syntaxes, path, language, line)
            });
            // A changed first line can select another language.
            Some(Parsers {
                new: State::new(new, theme),
                old: (!std::ptr::eq(new, old)).then(|| State::new(old, theme)),
            })
        });
        let Some(mut parsers) = parsers else {
            return;
        };
        let mut checkpoints = Vec::new();
        let mut rows = Vec::new();
        for (index, (kind, text)) in (start..).zip(&slice) {
            if cancel.is_cancelled() {
                return;
            }
            if index.is_multiple_of(CHECKPOINT_ROWS) {
                checkpoints.push((index, parsers.clone()));
            }
            let retain = window.contains(&index);
            let spans = parsers.line(*kind, text.as_deref(), retain);
            if retain {
                rows.push((index, spans));
            }
        }
        let end = start + slice.len();
        if end.is_multiple_of(CHECKPOINT_ROWS) {
            checkpoints.push((end, parsers));
        }
        let _ = sender.send(BackgroundResult::HunkPeekSyntax(Colored {
            popup,
            request,
            checkpoints,
            rows,
        }));
    });
    if let Some(peek) = &mut app.hunk_peek {
        peek.syntax.job = Some(job);
    }
}

/// Returns whether a color changed.
pub(crate) fn colored(app: &mut App, done: Colored) -> bool {
    let popup = app.hunk_popup_generation;
    let Some(peek) = app
        .hunk_peek
        .as_mut()
        .filter(|peek| popup == done.popup && peek.syntax.request == done.request)
    else {
        return false;
    };
    peek.syntax.job = None;
    peek.syntax.checkpoints.extend(done.checkpoints);
    let mut changed = false;
    for (index, spans) in done.rows {
        let row = &mut peek.rows[index];
        row.parsed = true;
        if row.highlighted != spans {
            row.highlighted = spans;
            changed = true;
        }
    }
    // Continue with the next slice, or with rows scrolled to meanwhile.
    refresh(app);
    changed
}
