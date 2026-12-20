//! Parse the two complete file versions in source order. The displayed rows
//! can interleave revisions or hide context, but the parsers never do.
use super::{
    CHECKPOINT_INTERVAL, DEFAULT_WORK_BUDGET, Highlighter, INLINE_PASS_LINES, MAX_LINES_PER_BATCH,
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

const LOCAL_CONTEXT_LINES: usize = 16;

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
    scroll: Option<usize>,
    height: usize,
}

impl DiffPreview {
    pub(crate) fn new(
        app: &App,
        path: &Path,
        lines: Option<usize>,
        expanded: &[Range<usize>],
        scroll: Option<usize>,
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
        let target_scroll = self.scroll.unwrap_or_else(|| {
            cache
                .hunks
                .first()
                .map_or(0, |hunk| hunk.target_start)
                .saturating_sub(10)
        });
        let ranges = match self.lines {
            Some(lines) => cache.context_ranges(lines, None, &self.expanded),
            None => std::iter::once(0..cache.rows.len()).collect(),
        };
        // Cover both panes. Inline replacements and wrapped rows take at least
        // as much screen space as their corresponding aligned row.
        // Inline scroll anchors include deletions before the first target line.
        let first = cache
            .inline_rows
            .get(cache.inline_row_for_target_line(target_scroll))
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
        for lines in &mut pending {
            lines.sort_unstable_by_key(|&(line, _)| line);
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

struct DiffCheckpointCache {
    context: DiffHighlightContext,
    same_syntax: bool,
    lines: [BTreeMap<usize, TextMateState>; 2],
}

pub(crate) struct DiffHighlightSources {
    rows: Arc<Vec<AlignedDiffRow>>,
    source_rows: [Vec<usize>; 2],
    /// Maximal contiguous aligned row ranges where both revisions are identical.
    unchanged_runs: Vec<Range<usize>>,
    /// Number of leading identical rows starting at line 0 on both sides.
    unchanged_prefix: usize,
    checkpoints: Mutex<Option<DiffCheckpointCache>>,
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
        let mut unchanged_runs: Vec<Range<usize>> = Vec::new();
        let mut run_start: Option<usize> = None;
        for (index, row) in rows.iter().enumerate() {
            for (side, line) in [row.left_line, row.right_line].into_iter().enumerate() {
                if let Some(line) = line {
                    debug_assert_eq!(line, source_rows[side].len());
                    source_rows[side].push(index);
                }
            }
            let unchanged = row.hidden_lines == 0
                && row.left_kind == ' '
                && row.right_kind == ' '
                && row.left_line.is_some()
                && row.right_line.is_some();
            if unchanged {
                run_start.get_or_insert(index);
            } else if let Some(start) = run_start.take() {
                unchanged_runs.push(start..index);
            }
        }
        if let Some(start) = run_start {
            unchanged_runs.push(start..rows.len());
        }
        let unchanged_prefix = unchanged_runs
            .first()
            .filter(|run| run.start == 0)
            .map_or(0, |run| run.end);
        Self {
            rows,
            source_rows,
            unchanged_runs,
            unchanged_prefix,
            checkpoints: Mutex::new(None),
        }
    }

    fn unchanged_run_containing(&self, row_idx: usize) -> Option<Range<usize>> {
        let idx = self
            .unchanged_runs
            .partition_point(|run| run.end <= row_idx);
        self.unchanged_runs
            .get(idx)
            .filter(|run| run.start <= row_idx && row_idx < run.end)
            .cloned()
    }

    /// Distance from the nearest authoritative checkpoint to the first pending
    /// line across active sides.
    pub(crate) fn nearest_checkpoint_distance(
        &self,
        context: &DiffHighlightContext,
        pending: &[Vec<(usize, u64)>; 2],
    ) -> usize {
        let guard = self.checkpoints.lock().unwrap();
        let cache = guard.as_ref().filter(|cache| cache.context == *context);
        let mut max_dist = 0usize;
        for (side, lines) in pending.iter().enumerate() {
            let Some(&(first, _)) = lines.first() else {
                continue;
            };
            let nearest = cache
                .and_then(|cache| cache.lines[side].range(..=first).next_back())
                .map_or(0, |(&line, _)| line);
            max_dist = max_dist.max(first.saturating_sub(nearest));
        }
        max_dist
    }

    /// Ensure the checkpoint cache is initialized for `context` and fetch the
    /// starting checkpoint for `side` (plus optional `side == 0` checkpoints for
    /// cross-side convergence teleport).
    fn ensure_start(
        &self,
        context: &DiffHighlightContext,
        first_lines: &[String; 2],
        (syntaxes, themes): (&SyntaxRegistry, &ThemeSet),
        side: usize,
        first_target: usize,
    ) -> Option<(bool, usize, TextMateState, Vec<(usize, TextMateState)>)> {
        let theme = select_theme(themes, &context.theme_key)?;
        let mut guard = self.checkpoints.lock().unwrap();
        if guard.as_ref().is_none_or(|cache| cache.context != *context) {
            let left_syntax = select_syntax(
                syntaxes,
                Some(&context.file_path),
                context.language.as_deref(),
                &first_lines[0],
            );
            let right_syntax = select_syntax(
                syntaxes,
                Some(&context.file_path),
                context.language.as_deref(),
                &first_lines[1],
            );
            let same_syntax = std::ptr::eq(left_syntax, right_syntax);
            let left_init = TextMateState::new(left_syntax, theme);
            let right_init = if same_syntax {
                left_init.clone()
            } else {
                TextMateState::new(right_syntax, theme)
            };
            *guard = Some(DiffCheckpointCache {
                context: context.clone(),
                same_syntax,
                lines: [
                    BTreeMap::from([(0, left_init)]),
                    BTreeMap::from([(0, right_init)]),
                ],
            });
        }
        let cache = guard.as_ref().unwrap();
        let (&line, state) = cache.lines[side]
            .range(..=first_target)
            .next_back()
            .unwrap();
        let side0_cps = if side == 1 && cache.same_syntax {
            cache.lines[0]
                .iter()
                .map(|(&l, s)| (l, s.clone()))
                .collect()
        } else {
            Vec::new()
        };
        Some((cache.same_syntax, line, state.clone(), side0_cps))
    }

    fn flush_checkpoints(
        &self,
        context: &DiffHighlightContext,
        side: usize,
        saved: Vec<(usize, TextMateState)>,
    ) {
        if saved.is_empty() {
            return;
        }
        if let Some(cache) = self
            .checkpoints
            .lock()
            .unwrap()
            .as_mut()
            .filter(|cache| cache.context == *context)
        {
            if side == 0 && cache.same_syntax {
                for (line, state) in saved {
                    if line <= self.unchanged_prefix {
                        cache.lines[1].insert(line, state.clone());
                    }
                    cache.lines[0].insert(line, state);
                }
            } else {
                cache.lines[side].extend(saved);
            }
        }
    }

    /// Run a fast exact pass inline before painting when the nearest checkpoint
    /// is close enough to finish within `INLINE_PASS_LINES` and `deadline`.
    pub(crate) fn highlight_inline_exact(
        &self,
        context: &DiffHighlightContext,
        first_lines: &[String; 2],
        pending: &[Vec<(usize, u64)>; 2],
        sets: (&SyntaxRegistry, &ThemeSet),
        deadline: Instant,
    ) -> Option<Vec<FragmentHighlightEntry>> {
        let mut total_work = 0usize;
        for (side, lines) in pending.iter().enumerate() {
            let (Some(&(first, _)), Some(&(last, _))) = (lines.first(), lines.last()) else {
                continue;
            };
            let dist = {
                let guard = self.checkpoints.lock().unwrap();
                let nearest = guard
                    .as_ref()
                    .filter(|cache| cache.context == *context)
                    .and_then(|cache| cache.lines[side].range(..=first).next_back())
                    .map_or(0, |(&line, _)| line);
                last.saturating_sub(nearest).saturating_add(1)
            };
            total_work = total_work.saturating_add(dist);
        }
        if total_work == 0 || total_work > INLINE_PASS_LINES {
            return None;
        }
        let (entries, complete) = self.highlight_inner(
            context,
            first_lines,
            pending,
            sets,
            &mut || Instant::now() >= deadline,
            None,
            Some(deadline),
            false,
        );
        complete.then_some(entries)
    }

    /// Produce best-effort local colors without touching exact checkpoints.
    /// Returns `None` if interrupted before completing all requested rows.
    pub(crate) fn highlight_provisional(
        &self,
        context: &DiffHighlightContext,
        first_lines: &[String; 2],
        pending: &[Vec<(usize, u64)>; 2],
        (syntaxes, themes): (&SyntaxRegistry, &ThemeSet),
        deadline: Option<Instant>,
        cancel: Option<&CancellationToken>,
    ) -> Option<Vec<FragmentHighlightEntry>> {
        let theme = select_theme(themes, &context.theme_key)?;
        let left_syntax = select_syntax(
            syntaxes,
            Some(&context.file_path),
            context.language.as_deref(),
            &first_lines[0],
        );
        let right_syntax = select_syntax(
            syntaxes,
            Some(&context.file_path),
            context.language.as_deref(),
            &first_lines[1],
        );
        let mut entries = Vec::with_capacity(pending.iter().map(Vec::len).sum());
        let mut text = String::new();
        let mut comments = Vec::new();
        let mut parsed = 0usize;
        for (side, lines) in pending.iter().enumerate() {
            let Some(&(first, _)) = lines.first() else {
                continue;
            };
            let syntax = if side == 0 { left_syntax } else { right_syntax };
            let mut state = TextMateState::new(syntax, theme);
            let mut locked = state.lock();
            let mut line = first.saturating_sub(LOCAL_CONTEXT_LINES);
            for &(target, hash) in lines {
                if target.saturating_sub(line) > LOCAL_CONTEXT_LINES * 2 {
                    line = target.saturating_sub(LOCAL_CONTEXT_LINES);
                    locked.reset_to_initial();
                }
                while line <= target {
                    if (parsed & 7 == 0)
                        && (cancel.is_some_and(CancellationToken::is_cancelled)
                            || deadline.is_some_and(|d| Instant::now() >= d))
                    {
                        return None;
                    }
                    let retain = line == target;
                    let row = &self.rows[self.source_rows[side][line]];
                    let source = if side == 0 {
                        row.left_text.as_str()
                    } else {
                        row.right_text.as_str()
                    };
                    let oversized = source.len() > MAX_SYNTAX_LINE_CHARS
                        && if side == 0 {
                            row.left_char_len()
                        } else {
                            row.right_char_len()
                        } > MAX_SYNTAX_LINE_CHARS;
                    if oversized {
                        locked.reset_to_initial();
                    } else if !retain {
                        locked.advance_bare(source.trim_end_matches(['\n', '\r']));
                    } else {
                        text.clear();
                        text.push_str(source);
                        Highlighter::normalize_line_for_highlighting(&mut text);
                        comments.clear();
                        let spans = locked.line(&text, true, &mut comments);
                        entries.push((
                            line,
                            hash,
                            spans
                                .into_iter()
                                .map(|(style, text)| (style, text.to_owned()))
                                .collect(),
                        ));
                    }
                    line += 1;
                    parsed += 1;
                }
            }
        }
        Some(entries)
    }

    pub(crate) fn highlight(
        &self,
        context: &DiffHighlightContext,
        first_lines: &[String; 2],
        pending: &[Vec<(usize, u64)>; 2],
        sets: (&SyntaxRegistry, &ThemeSet),
        cancel: &CancellationToken,
        provisional: Option<&mut Vec<FragmentHighlightEntry>>,
    ) -> (Vec<FragmentHighlightEntry>, bool) {
        let (entries, complete) = self.highlight_inner(
            context,
            first_lines,
            pending,
            sets,
            &mut || cancel.is_cancelled(),
            provisional,
            None,
            true,
        );
        (entries, !complete)
    }

    #[allow(clippy::too_many_arguments)]
    fn highlight_inner(
        &self,
        context: &DiffHighlightContext,
        first_lines: &[String; 2],
        pending: &[Vec<(usize, u64)>; 2],
        sets: (&SyntaxRegistry, &ThemeSet),
        cancelled: &mut impl FnMut() -> bool,
        mut provisional: Option<&mut Vec<FragmentHighlightEntry>>,
        deadline: Option<Instant>,
        allow_budget_yield: bool,
    ) -> (Vec<FragmentHighlightEntry>, bool) {
        if select_theme(sets.1, &context.theme_key).is_none() {
            return (Vec::new(), true);
        }
        let mut entries = Vec::with_capacity(pending.iter().map(Vec::len).sum());
        let mut all_complete = true;
        let mut side0_incomplete_prefix: Option<usize> = None;
        let mut side0_same_syntax = false;
        let mut text = String::new();
        let mut comments = Vec::new();
        for (side, pending_side) in pending.iter().enumerate() {
            let Some(&(first, _)) = pending_side.first() else {
                continue;
            };
            if cancelled() {
                all_complete = false;
                break;
            }
            let force_local = side == 1
                && side0_same_syntax
                && side0_incomplete_prefix.is_some_and(|stopped| first >= stopped);
            if force_local && provisional.is_none() {
                // `side == 0` already mirrored every checkpoint up to `stopped`
                // into `lines[1]`. Resume cleanly on the next slice.
                all_complete = false;
                break;
            }
            let Some((same_syntax, mut line, mut state, side0_cps)) =
                self.ensure_start(context, first_lines, sets, side, first)
            else {
                return (Vec::new(), true);
            };
            if side == 0 {
                side0_same_syntax = same_syntax;
            }
            let side_budget = if side == 0
                && same_syntax
                && pending[1]
                    .first()
                    .is_none_or(|&(first1, _)| first1 >= self.unchanged_prefix)
            {
                DEFAULT_WORK_BUDGET
            } else {
                DEFAULT_WORK_BUDGET / 2
            };
            let started = Instant::now();
            let mut parsed = 0usize;
            let mut local = force_local;
            let mut exact_stopped_at: Option<usize> = None;
            let mut saved = Vec::new();
            let mut prev_in_unchanged_run: Option<Range<usize>> = None;
            let mut locked = state.lock();
            let complete = 'parse: {
                for &(target, hash) in pending_side {
                    while line <= target {
                        if cancelled() {
                            if !local && parsed > 0 {
                                exact_stopped_at = Some(line);
                                saved.push((line, locked.checkpoint()));
                            }
                            break 'parse false;
                        }
                        let retain = line == target;
                        if !local
                            && !retain
                            && parsed != 0
                            && (parsed >= MAX_LINES_PER_BATCH
                                || (allow_budget_yield
                                    && (parsed & 15 == 0)
                                    && started.elapsed() >= side_budget)
                                || deadline
                                    .is_some_and(|d| (parsed & 15 == 0) && Instant::now() >= d))
                        {
                            exact_stopped_at = Some(line);
                            saved.push((line, locked.checkpoint()));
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
                            locked.reset_to_initial();
                        }
                        let row_idx = self.source_rows[side][line];
                        if !local && !retain && side == 1 && !side0_cps.is_empty() {
                            if let Some(run) = self.unchanged_run_containing(row_idx)
                                && let Some(left_line) = self.rows[row_idx].left_line
                                && let Ok(cp_idx) =
                                    side0_cps.binary_search_by_key(&left_line, |(l, _)| *l)
                                && locked.matches(&side0_cps[cp_idx].1)
                            {
                                let max_left = left_line + (run.end - row_idx);
                                let mut best = None;
                                for (cand_left, cand_state) in &side0_cps[cp_idx + 1..] {
                                    if *cand_left > max_left {
                                        break;
                                    }
                                    let cand_right = line + (*cand_left - left_line);
                                    if cand_right > target {
                                        break;
                                    }
                                    best = Some((cand_right, cand_state));
                                }
                                if let Some((far_right, far_state)) = best {
                                    line = far_right;
                                    locked.set_from(far_state);
                                    saved.push((line, far_state.clone()));
                                    continue;
                                }
                            }
                        }
                        if !local && line != 0 {
                            let is_prefix_boundary =
                                same_syntax && side == 0 && line == self.unchanged_prefix;
                            let exited_run = if same_syntax && side == 0 {
                                let cur = self.unchanged_run_containing(row_idx);
                                let exited = prev_in_unchanged_run.as_ref().is_some_and(|prev| {
                                    cur.as_ref().is_none_or(|c| c.start != prev.start)
                                });
                                prev_in_unchanged_run = cur;
                                exited
                            } else {
                                false
                            };
                            if line.is_multiple_of(CHECKPOINT_INTERVAL)
                                || is_prefix_boundary
                                || exited_run
                            {
                                saved.push((line, locked.checkpoint()));
                            }
                        }
                        let row = &self.rows[row_idx];
                        let source = if side == 0 {
                            row.left_text.as_str()
                        } else {
                            row.right_text.as_str()
                        };
                        let oversized = source.len() > MAX_SYNTAX_LINE_CHARS
                            && if side == 0 {
                                row.left_char_len()
                            } else {
                                row.right_char_len()
                            } > MAX_SYNTAX_LINE_CHARS;
                        if oversized {
                            // Match the editor's recovery policy for oversized lines.
                            locked.reset_to_initial();
                        } else if !retain {
                            locked.advance_bare(source.trim_end_matches(['\n', '\r']));
                        } else {
                            text.clear();
                            text.push_str(source);
                            Highlighter::normalize_line_for_highlighting(&mut text);
                            comments.clear();
                            let spans = locked.line(&text, true, &mut comments);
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
                        line += 1;
                        parsed += 1;
                    }
                }
                true
            };
            if !local
                && complete
                && parsed > 0
                && side == 0
                && same_syntax
                && line == self.unchanged_prefix
                && saved.last().is_none_or(|(last, _)| *last != line)
            {
                saved.push((line, locked.checkpoint()));
            }
            drop(locked);
            if side == 0
                && same_syntax
                && let Some(stopped) = exact_stopped_at
                && stopped < self.unchanged_prefix
            {
                side0_incomplete_prefix = Some(stopped);
            }
            self.flush_checkpoints(context, side, saved);
            all_complete &= complete && !local;
        }
        (entries, all_complete)
    }
}
