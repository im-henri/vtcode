//! Parse the two complete file versions in source order. The displayed rows
//! can interleave revisions or hide context, but the parsers never do.
use super::{
    CHECKPOINT_INTERVAL, DEFAULT_WORK_BUDGET, Highlighter, MAX_LINES_PER_BATCH,
    MAX_SYNTAX_LINE_CHARS, TextMateState, select_syntax, select_theme,
};
use crate::{
    app::AlignedDiffRow,
    background::{CancellationToken, FragmentHighlightEntry},
    textmate::{SyntaxRegistry, ThemeSet},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DiffHighlightContext {
    pub file_path: PathBuf,
    pub language: Option<String>,
    pub theme_key: String,
    pub registry_generation: u64,
}

struct Checkpoints {
    context: DiffHighlightContext,
    lines: BTreeMap<usize, TextMateState>,
}

pub(crate) struct DiffHighlightSources {
    rows: Arc<Vec<AlignedDiffRow>>,
    source_rows: [Vec<usize>; 2],
    checkpoints: [Mutex<Option<Checkpoints>>; 2],
}

impl std::fmt::Debug for DiffHighlightSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffHighlightSources")
            .field("line_counts", &self.source_rows.each_ref().map(Vec::len))
            .finish()
    }
}

impl DiffHighlightSources {
    pub(crate) fn new(rows: Arc<Vec<AlignedDiffRow>>) -> Self {
        let mut source_rows = [Vec::new(), Vec::new()];
        for (index, row) in rows.iter().enumerate() {
            for (side, line) in [row.left_line, row.right_line].into_iter().enumerate() {
                if let Some(line) = line {
                    debug_assert_eq!(line, source_rows[side].len());
                    source_rows[side].push(index);
                }
            }
        }
        Self {
            rows,
            source_rows,
            checkpoints: Default::default(),
        }
    }

    pub(crate) fn highlight(
        &self,
        context: &DiffHighlightContext,
        first_lines: &[String; 2],
        pending: &[Vec<(usize, u64)>; 2],
        syntaxes: &SyntaxRegistry,
        themes: &ThemeSet,
        cancel: &CancellationToken,
    ) -> (Vec<FragmentHighlightEntry>, bool) {
        let Some(theme) = select_theme(themes, &context.theme_key) else {
            return (Vec::new(), false);
        };
        let mut entries = Vec::with_capacity(pending.iter().map(Vec::len).sum());
        let mut needs_more = false;
        for (side, pending) in pending.iter().enumerate() {
            let Some(&(first, _)) = pending.first() else {
                continue;
            };
            if cancel.is_cancelled() {
                break;
            }
            let checkpoints = &self.checkpoints[side];
            let (mut line, mut state) = {
                let mut cache = checkpoints.lock().unwrap();
                if cache.as_ref().is_none_or(|cache| cache.context != *context) {
                    let syntax = select_syntax(
                        syntaxes,
                        Some(&context.file_path),
                        context.language.as_deref(),
                        &first_lines[side],
                    );
                    *cache = Some(Checkpoints {
                        context: context.clone(),
                        lines: BTreeMap::from([(0, TextMateState::new(syntax, theme))]),
                    });
                }
                let (&line, state) = cache
                    .as_ref()
                    .unwrap()
                    .lines
                    .range(..=first)
                    .next_back()
                    .unwrap();
                (line, state.clone())
            };
            let started = Instant::now();
            let mut parsed = 0;
            let mut saved = Vec::new();
            let mut text = String::new();
            let complete = 'parse: {
                for &(target, hash) in pending {
                    if line < target
                        && let Some(cache) = checkpoints
                            .lock()
                            .unwrap()
                            .as_ref()
                            .filter(|cache| cache.context == *context)
                        && let Some((&at, checkpoint)) =
                            cache.lines.range(line..=target).next_back()
                    {
                        line = at;
                        state = checkpoint.clone();
                    }
                    while line <= target {
                        if cancel.is_cancelled() {
                            break 'parse false;
                        }
                        let retain = line == target;
                        if !retain
                            && parsed != 0
                            && (parsed >= MAX_LINES_PER_BATCH
                                || started.elapsed() >= DEFAULT_WORK_BUDGET / 2)
                        {
                            saved.push((line, state.clone()));
                            break 'parse false;
                        }
                        if line != 0 && line.is_multiple_of(CHECKPOINT_INTERVAL) {
                            saved.push((line, state.clone()));
                        }
                        let row = &self.rows[self.source_rows[side][line]];
                        let (source, len) = if side == 0 {
                            (&row.left_text, row.left_char_len())
                        } else {
                            (&row.right_text, row.right_char_len())
                        };
                        if len > MAX_SYNTAX_LINE_CHARS {
                            // Match the editor's recovery policy for oversized lines.
                            state = state.initial();
                        } else {
                            text.clear();
                            text.push_str(source);
                            Highlighter::normalize_line_for_highlighting(&mut text);
                            let spans = state.line(&text, retain, &mut Vec::new());
                            if retain {
                                entries.push((
                                    line,
                                    hash,
                                    spans
                                        .into_iter()
                                        .map(|(style, text)| (style, text.to_owned()))
                                        .collect(),
                                ));
                            }
                        }
                        line += 1;
                        parsed += 1;
                    }
                }
                true
            };
            if let Some(cache) = checkpoints
                .lock()
                .unwrap()
                .as_mut()
                .filter(|cache| cache.context == *context)
            {
                cache.lines.extend(saved);
            }
            needs_more |= !complete;
        }
        (entries, needs_more)
    }
}
