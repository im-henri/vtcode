//! Parse the two complete file versions in source order. The displayed rows
//! can interleave revisions or hide context, but the parsers never do.
use super::{
    CHECKPOINT_INTERVAL, DEFAULT_WORK_BUDGET, Highlighter, MAX_LINES_PER_BATCH,
    MAX_SYNTAX_LINE_CHARS, TextMateState, select_syntax, select_theme,
};
use crate::{
    app::{AlignedDiffRow, App, DiffRenderCache},
    app_source_control::SourceControlSender,
    background::{BackgroundResult, CancellationToken, FragmentHighlightEntry},
    textmate::{SyntaxRegistry, ThemeSet},
};
use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};

const LOCAL_CONTEXT_LINES: usize = 8;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DiffHighlightContext {
    pub file_path: PathBuf,
    pub language: Option<String>,
    pub theme_key: String,
    pub registry_generation: u64,
}

/// Prepare the initial screen on the same worker that reads the revisions.
/// Sending its colors first keeps a cold diff from painting a plain-text frame.
pub(crate) struct DiffPreview {
    context: DiffHighlightContext,
    syntaxes: Arc<SyntaxRegistry>,
    themes: Arc<ThemeSet>,
    lines: Option<usize>,
    expanded: Vec<Range<usize>>,
    scroll: usize,
    height: usize,
}

impl DiffPreview {
    pub(crate) fn new(
        app: &App,
        path: &Path,
        lines: Option<usize>,
        expanded: &[Range<usize>],
        scroll: usize,
    ) -> Self {
        let (syntaxes, themes) = app.highlighter.shared_sets();
        let language = app.language_override_for_path(path).or_else(|| {
            crate::file_associations::resolve(&app.language_associations, path)
                .map(|(_, language)| language.to_owned())
        });
        Self {
            context: DiffHighlightContext {
                file_path: path.to_owned(),
                language,
                theme_key: app.syntax_theme.clone(),
                registry_generation: app.highlighter.registry_generation(),
            },
            syntaxes,
            themes,
            lines,
            expanded: expanded.to_vec(),
            scroll,
            height: app
                .editor_area
                .map_or(0, |area| usize::from(area.height))
                .max(50),
        }
    }

    pub(crate) fn prepare(
        mut self,
        cache: &DiffRenderCache,
        resolved_path: Option<&Path>,
        sender: &SourceControlSender,
    ) {
        // A commit read can resolve a repository-relative or remote path.
        if let Some(path) = resolved_path {
            self.context.file_path = path.to_owned();
        }
        if sender.is_cancelled() || cache.rows.is_empty() {
            return;
        }
        let ranges = match self.lines {
            Some(lines) => cache.context_ranges(lines, None, &self.expanded),
            None => std::iter::once(0..cache.rows.len()).collect(),
        };
        // Cover both panes. Inline replacements and wrapped rows take at least
        // as much screen space as their corresponding aligned row.
        // Inline scroll anchors include deletions before the first target line.
        let first = cache
            .inline_rows
            .get(cache.inline_row_for_target_line(self.scroll))
            .map_or(0, |row| row.aligned_row);
        let mut pending = [Vec::new(), Vec::new()];
        let mut seen = rustc_hash::FxHashSet::default();
        for index in ranges
            .into_iter()
            .flat_map(|range| range.start.max(first)..range.end)
            .take(self.height)
        {
            let candidates = cache.rows[index].highlight_candidates();
            for (side, (line, len, hash)) in candidates.into_iter().enumerate() {
                if let Some(line) = line
                    && len <= MAX_SYNTAX_LINE_CHARS
                    && seen.insert((line, hash))
                {
                    pending[side].push((line, hash));
                }
            }
        }
        if seen.is_empty() {
            return;
        }
        let mut provisional = Vec::new();
        let (entries, _) = cache.syntax_sources.highlight(
            &self.context,
            &cache.syntax_first_lines,
            &pending,
            (&self.syntaxes, &self.themes),
            sender.cancellation(),
            Some(&mut provisional),
        );
        let _ = sender.send(BackgroundResult::HighlightFragments {
            registry_generation: self.context.registry_generation,
            file_path: self.context.file_path,
            theme_key: self.context.theme_key,
            language: self.context.language,
            entries,
            provisional,
            resume: None,
        });
    }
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
        (syntaxes, themes): (&SyntaxRegistry, &ThemeSet),
        cancel: &CancellationToken,
        mut provisional: Option<&mut Vec<FragmentHighlightEntry>>,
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
            let mut local = false;
            let mut saved = Vec::new();
            let mut text = String::new();
            let complete = 'parse: {
                for &(target, hash) in pending {
                    if !local
                        && line < target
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
                        if !local
                            && !retain
                            && parsed != 0
                            && (parsed >= MAX_LINES_PER_BATCH
                                || started.elapsed() >= DEFAULT_WORK_BUDGET / 2)
                        {
                            saved.push((line, state.clone()));
                            if provisional.is_none() {
                                break 'parse false;
                            }
                            // Keep the initial preview responsive even when the first
                            // hunk is deep in a file. Parse nearby context in order,
                            // but never promote local state into exact checkpoints.
                            local = true;
                        }
                        if local && target - line > LOCAL_CONTEXT_LINES {
                            line = target - LOCAL_CONTEXT_LINES;
                            state = state.initial();
                        }
                        if !local && line != 0 && line.is_multiple_of(CHECKPOINT_INTERVAL) {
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
                                let output = if local {
                                    provisional.as_deref_mut().unwrap()
                                } else {
                                    &mut entries
                                };
                                output.push((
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
            needs_more |= !complete || local;
        }
        (entries, needs_more)
    }
}
