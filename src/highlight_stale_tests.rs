//! Randomized check of everything around the syntax cache: real editor
//! commands, split panes, scheduling, background results and repaint signals.
//! The driver paints exactly when the event loop would. Once work settles, the
//! colors last painted must match a fresh parse of the final text.
use super::*;
use crate::highlight::{HighlightSpans, Highlighter};
use ropey::Rope;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const VIEW: usize = 40;

fn c_source(lines: usize) -> String {
    (0..lines)
        .map(|line| match line % 9 {
            0 => format!("int value_{line} = {line};\n"),
            1 => format!("/* note {line} */ call({line});\n"),
            2 => "    if (ready) { run(\"text\"); }\n".into(),
            3 => format!("// line comment {line}\n"),
            4 => "\tchar *s = \"quoted\";\n".into(),
            5 => "\n".into(),
            6 => "#if FEATURE\n".into(),
            7 => "#endif\n".into(),
            _ => format!("return value_{line};\n"),
        })
        .collect()
}

fn python_source(lines: usize) -> String {
    (0..lines)
        .map(|line| match line % 7 {
            0 => format!("def call_{line}(a, b={line}):\n"),
            1 => format!("    \"\"\"doc {line}\"\"\"\n"),
            2 => "    text = 'one' + \"two\"\n".into(),
            3 => "    return {'a': [1, 2], 'b': (3,)}\n".into(),
            4 => "\n".into(),
            5 => format!("# comment {line}\n"),
            _ => format!("class Name{line}: pass\n"),
        })
        .collect()
}

fn verilog_source(lines: usize) -> String {
    (0..lines)
        .map(|line| match line % 7 {
            0 => format!("module m{line} (input logic clk, output logic [7:0] q);\n"),
            1 => "  always_ff @(posedge clk) begin\n".into(),
            2 => format!("    q <= 8'h{:02x}; // set\n", line % 256),
            3 => "  end\n".into(),
            4 => "  `ifdef SIM\n".into(),
            5 => "  initial $display(\"hello %0d\", q);\n".into(),
            _ => "endmodule\n".into(),
        })
        .collect()
}

fn markdown_source(lines: usize) -> String {
    (0..lines)
        .map(|line| match line % 8 {
            0 => format!("# Heading {line}\n"),
            1 => "Some *text* with `code`.\n".into(),
            2 => "```c\n".into(),
            3 => format!("int x = {line};\n"),
            4 => "```\n".into(),
            5 => "- item\n".into(),
            6 => "> quote\n".into(),
            _ => "\n".into(),
        })
        .collect()
}

fn reference(
    rope: &Rope,
    path: &Path,
    language: Option<&str>,
    theme: &str,
    app: &App,
) -> Vec<HighlightSpans> {
    let mut highlighter = Highlighter::new();
    let (syntaxes, themes) = app.highlighter.shared_sets();
    let lines = rope.len_lines();
    let job = highlighter
        .prepare_job(rope, path, 0, None, 0..lines, language, theme)
        .unwrap();
    let batch = job.run_with_budget(
        rope,
        &syntaxes,
        &themes,
        &mut || false,
        Duration::from_secs(60),
    );
    batch.entries.into_iter().map(|entry| entry.spans).collect()
}

type Painted = Vec<(usize, String, Option<HighlightSpans>)>;

struct Driver {
    app: App,
    path: PathBuf,
    /// Text of the last scheduled request in the editing pane.
    scheduled: Rope,
    painted: [Painted; 2],
    log: Vec<String>,
}

fn visible_rows(editor: &Editor) -> Vec<usize> {
    (0..VIEW)
        .filter_map(|row| editor.visible_line_at(editor.scroll_offset, row))
        .filter(|&line| line < editor.rope.len_lines())
        .collect()
}

impl Driver {
    fn new(path: &str, text: &str, split: bool) -> Self {
        let mut app = App::test_new();
        // Save and reload use the file, so each run owns its folder.
        let folder = tempfile::tempdir().unwrap().keep();
        let path = folder.join(path);
        std::fs::write(&path, text).unwrap();
        let mut editor = Editor::test_with_text(text);
        editor.saved_rope = Some(editor.rope.clone());
        editor.file_path = Some(path.clone());
        editor.viewport_height = VIEW;
        let scheduled = editor.rope.clone();
        app.tabs = vec![Tab::new_file(editor)];
        app.active_tab = 0;
        if split {
            app.split_editor_tab(0, crate::app::TabDropZone::Right);
            assert_eq!(app.groups.len(), 2);
        }
        let mut driver = Self {
            app,
            path,
            scheduled,
            painted: [Vec::new(), Vec::new()],
            log: Vec::new(),
        };
        driver.draw();
        driver
    }

    /// The event loop refreshes caches and then paints every visible pane.
    fn draw(&mut self) {
        self.app.sync_duplicate_file_tabs();
        self.check_dirty_range();
        self.app.refresh_visible_highlights_async();
        self.app.inline_highlight_changed = false;
        self.record_scheduled();
        let groups = self.app.groups.len().max(1);
        for group in 0..groups {
            let active = group == self.app.active_group || self.app.groups.is_empty();
            let tab = if active {
                &self.app.tabs[self.app.active_tab]
            } else {
                &self.app.groups[group].tabs[self.app.groups[group].active_tab]
            };
            let editor = &tab.editor;
            let rows: Vec<_> = visible_rows(editor)
                .into_iter()
                .map(|line| (line, editor.rope.line(line).to_string()))
                .collect();
            let version = editor.content_version;
            let language = editor.syntax_language_token().map(str::to_owned);
            self.painted[group] = rows
                .into_iter()
                .map(|(line, text)| {
                    let spans = self
                        .app
                        .highlighter
                        .render_line(
                            &text,
                            line,
                            Some(&self.path),
                            language.as_deref(),
                            &self.app.syntax_theme,
                            version,
                        )
                        .map(|line| line.spans.as_ref().clone());
                    if let Some(spans) = &spans {
                        let shown: String = spans.iter().map(|(_, text)| text.as_str()).collect();
                        assert_eq!(
                            shown.trim_end_matches(['\r', '\n']),
                            text.trim_end_matches(['\r', '\n']),
                            "line {line} paints the text of another line\n{}",
                            self.log.join("\n")
                        );
                    }
                    (line, text, spans)
                })
                .collect();
        }
        // Painting sets the viewport size; the event loop then asks again.
        for tab in (self.app.tabs.iter_mut())
            .chain(self.app.groups.iter_mut().flat_map(|group| &mut group.tabs))
        {
            tab.editor.viewport_height = VIEW;
        }
        self.app.refresh_visible_highlights_async();
        if std::mem::take(&mut self.app.inline_highlight_changed) {
            self.draw();
        }
    }

    /// Every editing command must report all lines that it changed.
    fn check_dirty_range(&mut self) {
        let editor = self.app.editor().unwrap();
        let (old, new) = (&self.scheduled, &editor.rope);
        if !old.is_instance(new) {
            let (from, through) = editor.syntax_dirty_range().unwrap_or((usize::MAX, 0));
            let delta = new.len_lines() as i128 - old.len_lines() as i128;
            for line in 0..new.len_lines() {
                let previous = if line < from {
                    line as i128
                } else if line > through {
                    line as i128 - delta
                } else {
                    continue;
                };
                let same = usize::try_from(previous)
                    .ok()
                    .filter(|&line| line < old.len_lines())
                    .is_some_and(|previous| old.line(previous) == new.line(line));
                assert!(
                    same,
                    "line {line} changed outside the reported range {from}..={through} \
                     (delta {delta})\n{}",
                    self.log.join("\n")
                );
            }
        }
    }

    /// Scheduling hands pending edits to the cache and clears their range.
    fn record_scheduled(&mut self) {
        let editor = self.app.editor().unwrap();
        if editor.syntax_dirty_range().is_none() {
            self.scheduled = editor.rope.clone();
        }
    }

    fn poll(&mut self) {
        self.check_dirty_range();
        let redraw = self.app.poll_background_results();
        self.record_scheduled();
        if redraw {
            self.draw();
        }
    }

    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut quiet = 0;
        while quiet < 3 {
            assert!(
                Instant::now() < deadline,
                "never settled\n{}",
                self.log.join("\n")
            );
            self.poll();
            if self.app.background.has_active_jobs() || self.app.background.has_pending_results() {
                quiet = 0;
                std::thread::sleep(Duration::from_micros(200));
            } else {
                quiet += 1;
            }
        }
    }

    fn check(&mut self, seed: u64) {
        self.settle();
        let editor = self.app.editor().unwrap();
        let rope = editor.rope.clone();
        let language = editor.syntax_language_token().map(str::to_owned);
        let expected = reference(
            &rope,
            &self.path,
            language.as_deref(),
            &self.app.syntax_theme,
            &self.app,
        );
        for (group, painted) in self.painted.iter().enumerate() {
            for (line, text, spans) in painted {
                assert_eq!(*text, rope.line(*line).to_string());
                if spans.as_ref() != Some(&expected[*line]) {
                    panic!(
                        "seed {seed} pane {group} line {line} {text:?}\n got: {spans:?}\n\
                         want: {:?}\nlog:\n{}",
                        expected[*line],
                        self.log.join("\n")
                    );
                }
            }
        }
    }

    fn step(&mut self, rng: &mut Rng) {
        const TEXT: &[&str] = &[
            "/*",
            "*/",
            "\"\"\"",
            "```\n",
            "\n",
            "\n\n\n",
            "\"",
            "'",
            "// c\n",
            "#if X\n",
            "int a;\nint b;\n",
            "x",
            "é界",
            "{\n}\n",
            "<!--",
            "-->",
            "end\n",
            "\r\n",
        ];
        const CHARS: &[char] = &['a', '/', '*', '"', '\'', '{', '}', '(', ' ', '#', '`', '\\'];
        type Op = (&'static str, fn(&mut Editor));
        const OPS: &[Op] = &[
            ("backspace", |e| e.backspace_replacing_selection()),
            ("delete", |e| e.delete_replacing_selection()),
            ("newline", |e| e.insert_newline_replacing_selection()),
            ("tab", |e| e.insert_tab_replacing_selection()),
            ("undo", |e| e.undo()),
            ("undo", |e| e.undo()),
            ("redo", |e| e.redo()),
            ("delete line", |e| e.delete_line()),
            ("duplicate", |e| e.duplicate_line()),
            ("duplicate up", |e| e.duplicate_line_up()),
            ("move up", |e| e.move_line_up()),
            ("move down", |e| e.move_line_down()),
            ("join", |e| e.join_lines()),
            ("line above", |e| e.insert_line_above()),
            ("line below", |e| e.insert_line_below()),
            ("line comment", |e| e.toggle_line_comment()),
            ("block comment", |e| e.toggle_block_comment()),
            ("indent", |e| e.indent_lines()),
            ("dedent", |e| e.dedent_line()),
            ("delete word left", |e| e.delete_word_left()),
            ("delete word right", |e| e.delete_word_right()),
            ("delete to end", |e| e.delete_to_line_end()),
            ("delete to start", |e| e.delete_to_line_start()),
            ("cursor above", |e| e.add_cursor_above()),
            ("cursor below", |e| e.add_cursor_below()),
            ("next occurrence", |e| e.select_next_occurrence()),
            ("clear selection", |e| e.clear_selection()),
            ("multi backspace", |e| e.multi_cursor_backspace()),
            ("multi delete", |e| e.multi_cursor_delete()),
            ("transpose", |e| e.transpose_words()),
            ("to crlf", |e| e.convert_line_endings_to_crlf()),
            ("to lf", |e| e.convert_line_endings_to_lf()),
            ("trim", |e| {
                e.trim_trailing_whitespace();
            }),
            ("reverse", |e| e.reverse_lines()),
            ("toggle case", |e| e.toggle_case()),
            ("title case", |e| e.convert_to_title_case()),
            ("to spaces", |e| e.convert_indentation_to_spaces()),
            ("to tabs", |e| e.convert_indentation_to_tabs()),
            ("reindent", |e| e.reindent_lines()),
            ("fold", |e| {
                let line = e.cursor_line;
                let end = (line + 12).min(e.rope.len_lines() - 1);
                e.collapse_range(line, end);
            }),
            ("unfold all", |e| e.unfold_all()),
            ("surround", |e| {
                e.surround_selection("/*", "*/");
            }),
            ("lsp edits", |e| {
                // A language server's edit list: one near the caret, one far
                // below it, as a rename or formatting response would send.
                let len = e.rope.len_chars();
                let at = e.rope.line_to_char(e.cursor_line)
                    + e.cursor_col.min(e.line_len(e.cursor_line));
                let near = (at, (at + 7).min(len), "\"/* x\n".to_string());
                let far_start = (near.1 + len / 3).min(len);
                let far = (far_start, (far_start + 3).min(len), "*/ y".to_string());
                let edits = if far.0 > near.1 {
                    vec![near, far]
                } else {
                    vec![near]
                };
                let _ = crate::app_lsp_edits::apply_prepared(e, edits);
            }),
        ];
        let pick = rng.below(100);
        let (number, range) = (rng.below(1 << 30), 1 + rng.below(6));
        if (90..=94).contains(&pick) && self.app_step(number) {
            return;
        }
        let editor = self.app.editor_mut().unwrap();
        let before = editor.content_version;
        let label = match pick {
            0..=17 => {
                // Commands mostly follow the caret inside the viewport.
                let rows = visible_rows(editor);
                let line = if number % 8 == 0 {
                    number / 8 % editor.rope.len_lines()
                } else {
                    rows.get(number / 8 % rows.len().max(1))
                        .copied()
                        .unwrap_or(0)
                };
                let column = number % (editor.line_len(line) + 1);
                editor.extra_cursors.clear();
                editor.clear_selection();
                editor.set_cursor_without_scrolling(line, column);
                if number % 3 == 0 {
                    editor.start_selection();
                    let end = (line + range).min(editor.rope.len_lines() - 1);
                    editor.set_cursor_without_scrolling(end, editor.line_len(end) / 2);
                    if let Some(anchor) = editor.selection_anchor.as_mut() {
                        *anchor = (line, column);
                    }
                }
                format!("cursor {line}:{column}")
            }
            18..=37 => {
                let c = CHARS[number % CHARS.len()];
                if editor.extra_cursors.is_empty() {
                    editor.insert_char_replacing_selection(c);
                } else {
                    editor.multi_cursor_insert_char(c);
                }
                format!("type {c:?}")
            }
            38..=49 => {
                let text = TEXT[number % TEXT.len()];
                if editor.extra_cursors.is_empty() {
                    editor.paste_with_text(text);
                } else {
                    editor.multi_cursor_paste(text);
                }
                format!("paste {text:?}")
            }
            50..=89 => {
                let (name, op) = OPS[number % OPS.len()];
                op(editor);
                name.to_owned()
            }
            _ => {
                let lines = editor.visible_line_count();
                let row = if number % 2 == 0 {
                    number / 2 % lines
                } else {
                    (editor.visible_row_for_line(editor.scroll_offset) + number / 2 % 60)
                        .saturating_sub(30)
                        .min(lines - 1)
                };
                editor.scroll_offset = editor.line_for_visible_row(row);
                format!("scroll {}", editor.scroll_offset)
            }
        };
        let after = editor.content_version;
        self.log.push(format!(
            "{label} at {:?} v{before}->v{after} lines={}",
            (editor.cursor_line, editor.cursor_col),
            editor.rope.len_lines()
        ));
        if !self.app.groups.is_empty() && number % 12 == 0 {
            let other = 1 - self.app.active_group;
            self.app.switch_group(other);
            self.app.editor_mut().unwrap().refresh_document();
            self.log.push(format!("focus pane {other}"));
            self.scheduled = self.app.editor().unwrap().rope.clone();
        }
    }
}

impl Driver {
    /// Changes made by the app rather than by an editor command. Returns
    /// false when the picked operation does not apply right now.
    fn app_step(&mut self, number: usize) -> bool {
        const QUERIES: &[(&str, &str)] = &[
            ("value", "v"),
            ("int", "/*"),
            ("\"", "'"),
            ("/*", ""),
            ("def", "x\ny"),
            ("q", "\"\"\""),
            ("e", "```\n"),
        ];
        const LANGUAGES: &[Option<&str>] = &[None, Some("C"), Some("Python"), Some("Markdown")];
        let before = self.app.editor().unwrap().content_version;
        // Pending edit ranges must be right before an operation that may
        // schedule highlighting itself.
        self.check_dirty_range();
        let label = match number % 5 {
            0 => {
                let (query, replacement) = QUERIES[number / 5 % QUERIES.len()];
                self.app.search_query = query.into();
                self.app.replace_query = replacement.into();
                self.app.update_search();
                self.app.replace_all();
                self.app.search_query.clear();
                self.app.update_search();
                format!("replace all {query:?} -> {replacement:?}")
            }
            1 => {
                let language = LANGUAGES[number / 5 % LANGUAGES.len()];
                self.app.set_editor_language(language);
                format!("language {language:?}")
            }
            2 => {
                let keys: Vec<_> = (self.app.loaded_themes.iter())
                    .map(|theme| theme.config_key.clone())
                    .collect();
                let Some(key) = keys.get(number / 5 % keys.len().max(1)) else {
                    return false;
                };
                self.app.set_theme_by_key(key);
                format!("theme {key} ({})", self.app.syntax_theme)
            }
            3 => {
                if !self.app.editor().unwrap().modified {
                    return false;
                }
                // Finishing a save refreshes highlights itself. Paint pending
                // edits first so their ranges are checked by the usual path.
                self.draw();
                self.app.save_current_file();
                self.app
                    .wait_for_background(Duration::from_secs(10), |app| {
                        app.pending_file_saves.is_empty()
                    });
                "save".into()
            }
            _ => {
                // Another program rewrites a few lines of the saved file.
                let editor = self.app.editor_mut().unwrap();
                if editor.modified {
                    return false;
                }
                let mut lines: Vec<String> =
                    editor.rope.lines().map(|line| line.to_string()).collect();
                let at = number / 5 % lines.len().max(1);
                match number / 5 % 3 {
                    0 => lines.insert(at, "/* external\n".into()),
                    1 => {
                        lines.remove(at);
                    }
                    _ => lines[at] = "\"\"\" external\n".into(),
                }
                std::fs::write(&self.path, lines.concat()).unwrap();
                editor.reload_from_disk().unwrap();
                format!("external edit {at} + reload")
            }
        };
        // Language and theme changes refresh highlights themselves, which
        // hands pending edits to the cache as a paint would, and so does a
        // finished save. Other text changes must report their own range.
        if matches!(number % 5, 1..=3) {
            self.record_scheduled();
        }
        let editor = self.app.editor().unwrap();
        self.log.push(format!(
            "{label} v{before}->v{} lines={}",
            editor.content_version,
            editor.rope.len_lines()
        ));
        true
    }
}

fn fuzz(seed: u64, steps: usize, path: &str, text: &str) {
    let mut rng = Rng::new(seed);
    let mut driver = Driver::new(path, text, seed % 2 == 0);
    for step in 0..steps {
        driver.step(&mut rng);
        // Each step must report every line it changed.
        driver.check_dirty_range();
        // Several inputs can arrive before one paint.
        if rng.chance(75) {
            driver.draw();
        }
        if rng.chance(60) {
            if rng.chance(50) {
                std::thread::sleep(Duration::from_micros(300));
            }
            driver.poll();
        }
        if step % 20 == 19 {
            driver.draw();
            driver.check(seed);
        }
    }
}

#[test]
fn painted_syntax_matches_a_fresh_parse_after_real_editing_commands() {
    let seeds: u64 = std::env::var("VT_HIGHLIGHT_FUZZ_SEEDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(6);
    let first: u64 = std::env::var("VT_HIGHLIGHT_FUZZ_FIRST")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    for seed in first..first + seeds {
        let (path, text) = match seed % 5 {
            0 => ("fuzz.c", c_source(400)),
            1 => ("fuzz.py", python_source(350)),
            2 => ("fuzz.sv", verilog_source(350)),
            3 => ("fuzz.md", markdown_source(300)),
            _ => ("fuzz-long.c", c_source(2_500)),
        };
        fuzz(seed, 120, path, &text);
    }
}

/// Lines outside the reported range must equal the old lines at the same
/// distance from the edit.
fn assert_reported_range(before: &Rope, editor: &Editor) {
    let (from, through) = editor.syntax_dirty_range().expect("edit reported");
    let delta = editor.rope.len_lines() as i128 - before.len_lines() as i128;
    for line in (0..editor.rope.len_lines()).filter(|&line| line < from || line > through) {
        let previous = if line < from {
            line as i128
        } else {
            line as i128 - delta
        };
        let previous = usize::try_from(previous).expect("line exists before the edit");
        assert_eq!(
            before.line(previous),
            editor.rope.line(line),
            "line {line} changed outside {from}..={through}"
        );
    }
}

fn edited(text: &str, (line, column): (usize, usize), edit: fn(&mut Editor)) {
    let mut editor = Editor::test_with_text(text);
    editor.set_cursor_without_scrolling(line, column);
    editor.syntax_dirty_from = None;
    editor.syntax_dirty_through = None;
    let before = editor.rope.clone();
    edit(&mut editor);
    assert!(!editor.rope.is_instance(&before));
    assert_reported_range(&before, &editor);
}

#[test]
fn joining_and_deleting_lines_reports_the_line_above() {
    // Backspace at a line start, also through Ctrl+Backspace.
    edited("int a;\n/* b */\nint c;\n", (1, 0), |e| e.backspace());
    edited("int a;\n/* b */\nint c;\n", (1, 0), |e| {
        e.delete_word_left()
    });
    // Deleting the last line removes the line break above it.
    edited("int a;\nint b;\n/* c */", (2, 3), |e| e.delete_line());
    // A new line after a bare CR turns it into one CRLF break.
    edited("int a;\r/* b */\n", (1, 0), |e| e.insert_line_above());
}

fn exact_pass(
    highlighter: &mut Highlighter,
    rope: &Rope,
    version: u64,
    reported: Option<(usize, usize)>,
) {
    let path = Path::new("stale.c");
    let lines = rope.len_lines();
    let job = highlighter
        .prepare_job(rope, path, version, reported, 0..lines, None, "dark-plus")
        .expect("lines need colors");
    let (syntaxes, themes) = highlighter.shared_sets();
    let batch = job.run_with_budget(
        rope,
        &syntaxes,
        &themes,
        &mut || false,
        Duration::from_secs(60),
    );
    assert!(highlighter.apply_batch(batch));
}

fn shown(highlighter: &mut Highlighter, rope: &Rope, version: u64) -> Vec<Option<HighlightSpans>> {
    (0..rope.len_lines())
        .map(|line| {
            highlighter
                .render_line(
                    &rope.line(line).to_string(),
                    line,
                    Some(Path::new("stale.c")),
                    None,
                    "dark-plus",
                    version,
                )
                .map(|line| line.spans.as_ref().clone())
        })
        .collect()
}

fn fresh(rope: &Rope) -> Vec<Option<HighlightSpans>> {
    let mut highlighter = Highlighter::new();
    exact_pass(&mut highlighter, rope, 0, None);
    shown(&mut highlighter, rope, 0)
}

#[test]
fn the_cache_finds_edits_that_were_reported_wrong() {
    let mut highlighter = Highlighter::new();
    let old = Rope::from_str("int a;\nint b;\nint c;\n");
    exact_pass(&mut highlighter, &old, 1, None);
    // Opening a comment on line 0 turns the lines below into a comment, but
    // the command reports only line 2. Nothing may keep its old colors.
    let mut new = old.clone();
    new.insert(0, "/* ");
    exact_pass(&mut highlighter, &new, 2, Some((2, 2)));
    assert_eq!(shown(&mut highlighter, &new, 2), fresh(&new));
}

#[test]
fn a_reused_version_number_with_new_text_is_parsed_again() {
    // A reload restarts the editor's version counter.
    let mut highlighter = Highlighter::new();
    let old = Rope::from_str("int a;\nint b;\n");
    exact_pass(&mut highlighter, &old, 0, None);
    let new = Rope::from_str("/* a;\nint b; */\n");
    exact_pass(&mut highlighter, &new, 0, None);
    assert_eq!(shown(&mut highlighter, &new, 0), fresh(&new));
}

#[test]
fn equal_text_in_a_new_rope_keeps_its_colors() {
    let mut highlighter = Highlighter::new();
    let text = "int a;\n/* b */\n";
    let old = Rope::from_str(text);
    exact_pass(&mut highlighter, &old, 3, None);
    let path = Path::new("stale.c");
    // Undo back to identical text, or a reload of the unchanged file.
    let same = Rope::from_str(text);
    assert!(
        highlighter
            .prepare_job(&same, path, 4, Some((0, 1)), 0..3, None, "dark-plus")
            .is_none()
    );
    assert_eq!(shown(&mut highlighter, &same, 4), fresh(&same));
}

#[test]
fn a_keystroke_paints_final_colors_without_waiting_for_a_worker() {
    let mut driver = Driver::new("inline.c", &c_source(30), false);
    driver.settle();
    let editor = driver.app.editor_mut().unwrap();
    editor.set_cursor_without_scrolling(2, 0);
    editor.paste_with_text("/*");
    // The frame right after the key: no background result was polled.
    driver.draw();
    let rope = driver.app.editor().unwrap().rope.clone();
    let expected = reference(
        &rope,
        &driver.path,
        None,
        &driver.app.syntax_theme,
        &driver.app,
    );
    for (line, _, spans) in &driver.painted[0] {
        assert_eq!(spans.as_ref(), Some(&expected[*line]), "line {line}");
    }
    // Nor does a second frame follow for the same key.
    let deadline = Instant::now() + Duration::from_secs(5);
    while driver.app.background.has_active_jobs() || driver.app.background.has_pending_results() {
        assert!(Instant::now() < deadline);
        assert!(!driver.app.poll_background_results(), "repaint requested");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!driver.app.poll_background_results(), "repaint requested");
}

#[test]
fn scrolls_and_jumps_paint_colors_in_their_own_frame() {
    let text = c_source(3_000);
    let first_frame_matches = |driver: &mut Driver, what: &str| {
        // The frame right after the command: no background result was polled.
        driver.draw();
        let rope = driver.app.editor().unwrap().rope.clone();
        let expected = reference(
            &rope,
            &driver.path,
            None,
            &driver.app.syntax_theme,
            &driver.app,
        );
        for (line, _, spans) in &driver.painted[0] {
            assert_eq!(
                spans.as_ref(),
                Some(&expected[*line]),
                "{what}: line {line}"
            );
        }
    };
    let mut driver = Driver::new("jumps.c", &text, false);
    driver.settle();
    for _ in 0..3 {
        driver.app.editor_mut().unwrap().page_down();
        first_frame_matches(&mut driver, "page down");
        driver.settle();
    }
    // Checkpoints already cover the file after settling.
    driver.app.editor_mut().unwrap().set_cursor(2_000, 0);
    first_frame_matches(&mut driver, "jump");

    // A file opened far down: the screen is colored from a fresh state. C
    // source without multiline context shows final colors either way.
    let mut far = Driver::new("far.c", "", false);
    let editor = far.app.editor_mut().unwrap();
    *editor = Editor::test_with_text(&text);
    editor.file_path = Some(far.path.clone());
    editor.viewport_height = VIEW;
    editor.set_cursor(2_500, 0);
    far.scheduled = editor.rope.clone();
    first_frame_matches(&mut far, "far open");
}

/// Frame-by-frame timeline of opening a large file far from its top, as
/// go-to-definition or a search result does. Manual:
/// `cargo test far_open_timeline -- --ignored --nocapture`.
#[test]
#[ignore = "manual timing"]
fn far_open_timeline() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app.rs")).unwrap();
    for target in [6500, 3000, 600] {
        let mut app = App::test_new();
        let path = std::env::temp_dir().join("far_open.rs");
        let mut editor = Editor::test_with_text(&text);
        editor.file_path = Some(path.clone());
        editor.viewport_height = VIEW;
        editor.set_cursor(target, 0);
        let scheduled = editor.rope.clone();
        app.tabs = vec![Tab::new_file(editor)];
        app.active_tab = 0;
        let mut driver = Driver {
            app,
            path,
            scheduled,
            painted: [Vec::new(), Vec::new()],
            log: Vec::new(),
        };
        let rope = driver.app.editor().unwrap().rope.clone();
        let expected = reference(
            &rope,
            &driver.path,
            None,
            &driver.app.syntax_theme,
            &driver.app,
        );
        let started = Instant::now();
        let mut frames = Vec::new();
        let record = |driver: &Driver, frames: &mut Vec<String>| {
            let painted = &driver.painted[0];
            let plain = painted.iter().filter(|row| row.2.is_none()).count();
            let wrong = painted
                .iter()
                .filter(|(line, _, spans)| spans.as_ref().is_some_and(|s| *s != expected[*line]))
                .count();
            frames.push(format!(
                "{:>8.2?} rows {} plain {plain} wrong {wrong}",
                started.elapsed(),
                painted.len()
            ));
            plain == 0 && wrong == 0
        };
        driver.draw();
        let mut done = record(&driver, &mut frames);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done && Instant::now() < deadline {
            if driver.app.poll_background_results() {
                driver.draw();
                done = record(&driver, &mut frames);
            } else {
                std::thread::sleep(Duration::from_micros(100));
            }
        }
        eprintln!("TIMELINE open at line {target}:");
        for frame in frames {
            eprintln!("TIMELINE   {frame}");
        }
    }
}

/// Plain rows in the first frame after each scroll step of a settled file.
#[test]
#[ignore = "manual timing"]
fn scroll_first_frame_timeline() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app.rs")).unwrap();
    let mut driver = Driver::new("scroll.rs", &text, false);
    driver.settle();
    for (name, step) in [
        (
            "page down",
            (|e: &mut Editor| e.page_down()) as fn(&mut Editor),
        ),
        ("wheel 3", |e: &mut Editor| e.scroll_down(3)),
        ("jump +1000", |e: &mut Editor| {
            let line = (e.cursor_line + 1000).min(e.rope.len_lines() - 1);
            e.set_cursor(line, 0)
        }),
    ] {
        let mut firsts = Vec::new();
        for _ in 0..6 {
            step(driver.app.editor_mut().unwrap());
            let started = Instant::now();
            driver.app.refresh_visible_highlights_async();
            let refresh = started.elapsed();
            driver.draw();
            let plain = driver.painted[0]
                .iter()
                .filter(|row| row.2.is_none())
                .count();
            let mut colored_after = None;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut current = plain;
            while current > 0 && Instant::now() < deadline {
                if driver.app.poll_background_results() {
                    driver.draw();
                    current = driver.painted[0]
                        .iter()
                        .filter(|row| row.2.is_none())
                        .count();
                } else {
                    std::thread::sleep(Duration::from_micros(100));
                }
            }
            if plain > 0 {
                colored_after = Some(started.elapsed());
            }
            firsts.push(format!(
                "{plain}{} [{refresh:.1?}]",
                colored_after.map_or(String::new(), |t| format!("({t:.1?})"))
            ));
            driver.settle();
        }
        eprintln!(
            "SCROLL {name:<10} plain rows in first frame: {}",
            firsts.join(" ")
        );
    }
}
