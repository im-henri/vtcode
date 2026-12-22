# Irosashi 0.3.0

This directory contains the crates.io 0.3.0 source, based on upstream commit
`51322fa8606e36250d023421a158f388756711ff` (MIT).

The tokenizer has three language-independent corrections to match
`microsoft/vscode-textmate` 9.3.2:

- Save the incoming anchor position when pushing a rule. Restore that position
  when popping it, rather than restoring the end of its own begin match.
- Apply injection rules during capture retokenization, as during normal scanning.
- Retokenize the exact captured prefix without appending a synthetic newline.

The application resolves token themes with the VS Code trie in
`src/textmate_theme.rs`; it does not use Irosashi's theme-rule ranking.

`Session::advance_line` computes the outgoing TextMate stack for offscreen
lines. It skips token emission, match-only scopes, and nested capture rendering.
Capture tokenization uses its own temporary stack. The outer scanner still
processes injections, begin and end rules, backreferences, and while conditions.

The scanner does not search the rest of the line with each pattern in turn, as
vscode-oniguruma does. `src/regex/start.rs` derives from a pattern's source which
bytes can be at the start of a match, which can precede it, and whether the start
must be a word boundary. `Walk` in `src/regex/scanner.rs` turns these into bit rows
per byte, visits each position of the line once, and runs (with `onig_match`) only
the patterns that can start there, in rule order. The first match is the leftmost
one with the lowest index, as before. Patterns with an unknown start (`\K`,
conditionals, some option groups, or starts too broad to help) still go through the
cached search, whose best result bounds the walk. While `\G` can match, a result
is kept only for the position it was found from.

Both source analyses are checked against the engine over every bundled pattern by
`regex::start::tests`; run them with `cargo test --release --lib regex::` in this
directory after a change to either. The session maps use `rustc-hash`.

The scanner skips a regex search that cannot match, using `src/regex/prefilter.rs`.
It derives the text every match must contain (a literal run, or one of up to six
alternatives such as the three backticks of a Markdown fence) and whether a
match must start a line. Constructs it does not fully understand derive nothing.
A skipped search reports no match, exactly as the engine would. It also caches a
per-line 128-bit ASCII `LineMask` to evaluate required ASCII bytes, positive
character classes (`[0-9]`, `[A-Z]`, `\d`/`\w`/`\s` on pure-ASCII lines), and
multi-branch alternations without a branch-count cap. It also reports the
position after which the required text no longer occurs, where attempts stop.
Case-insensitive and extended patterns are analyzed too. `Session` reuses its
`WorkStack` and cached scanner context IDs across consecutive lines. To check a
change, compare `examples/diff_tokens.rs` output before and after over a mixed
corpus, and time it with `examples/bench_lines.rs`.

Filename detection preserves exact extension mappings before falling back to a
case-insensitive match. A registration for `.C` must not overwrite `.c`, nor
`.M` overwrite `.m`. This applies to grammar file types, builder registrations,
and immutable registry updates; exact filenames retain their priority.

The embedded grammar catalog is owned by the application and lives in
`grammars/bundled` at the repository root. The registry's `include_dir!` path and
the corpus tests reference that directory instead of `assets/grammars`. The
grammar bytes and catalog metadata are unchanged. This vendored crate is built
as part of the VTCode repository, which supplies those assets.

Regression references cover every bundled grammar in four themes. Generate them
with `scripts/tests/generate_textmate_reference.cjs`; embedded dependencies are
registered before comparison so capture includes see the complete catalog.

Grammar hashes and upstream provenance are in `grammars/BUNDLED-GRAMMARS.json`
at the application root; `assets/provenance.lock.json` retains the upstream lock.
Additional grammar licenses and notices are distributed in
`grammars/TEXTMATE-GRAMMARS-NOTICE` at the application root.
