//! Diff fragments share document/theme/language keys. A warm row lookup uses
//! borrowed keys and never constructs PathBufs or Strings on the paint thread.
use super::{
    HighlightSpans, MAX_CACHED_LINES_PER_DOCUMENT, select_syntax, select_theme, span_bytes,
};
use crate::textmate::{Style, SyntaxRegistry, ThemeSet};
use rustc_hash::FxHashMap;
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

/// Resolve the document's grammar once per batch, using its real first line.
/// Each diff row still starts a fresh parser because adjacent rows may belong
/// to different revisions or omit context.
pub(crate) struct FragmentHighlighter {
    state: Option<crate::textmate_backend::State>,
}
impl FragmentHighlighter {
    pub(crate) fn new(
        first_line: &str,
        file_path: Option<&Path>,
        language: Option<&str>,
        theme_key: &str,
        syntax_set: &SyntaxRegistry,
        theme_set: &ThemeSet,
    ) -> Self {
        let syntax = select_syntax(syntax_set, file_path, language, first_line);
        Self {
            state: select_theme(theme_set, theme_key)
                .map(|theme| crate::textmate_backend::State::new(syntax, theme)),
        }
    }
    pub(crate) fn highlight_line(&self, line: &str) -> HighlightSpans {
        self.state.as_ref().map_or_else(
            || vec![(Style::default(), line.to_owned())],
            |state| {
                state
                    .initial()
                    .line(line, true, &mut Vec::new())
                    .into_iter()
                    .map(|(s, t)| (s, t.to_owned()))
                    .collect()
            },
        )
    }
}

struct FragmentEntry {
    spans: Rc<HighlightSpans>,
    bytes: usize,
    stamp: u64,
}

type Lines = FxHashMap<(usize, u64), FragmentEntry>;
const MAX_CACHED_FRAGMENT_BYTES: usize = 8 * 1024 * 1024;
const CACHED_FRAGMENTS_AFTER_EVICTION: usize = 4_000;
const CACHED_FRAGMENT_BYTES_AFTER_EVICTION: usize = 6 * 1024 * 1024;

#[derive(Default)]
struct Languages {
    inferred: Lines,
    explicit: FxHashMap<String, Lines>,
}

impl Languages {
    fn len(&self) -> usize {
        self.inferred.len() + self.explicit.values().map(Lines::len).sum::<usize>()
    }

    fn bytes(&self) -> usize {
        std::iter::once(&self.inferred)
            .chain(self.explicit.values())
            .flat_map(|lines| lines.values())
            .map(|entry| entry.bytes)
            .sum()
    }
}

#[derive(Default)]
pub(super) struct FragmentCache {
    documents: FxHashMap<PathBuf, FxHashMap<String, Languages>>,
    len: usize,
    bytes: usize,
    clock: u64,
}

impl FragmentCache {
    pub(super) fn get(
        &self,
        path: &Path,
        theme: &str,
        language: Option<&str>,
        line: usize,
        hash: u64,
    ) -> Option<Rc<HighlightSpans>> {
        let languages = self.documents.get(path)?.get(theme)?;
        let lines = match language {
            Some(language) => languages.explicit.get(language)?,
            None => &languages.inferred,
        };
        lines
            .get(&(line, hash))
            .map(|entry| Rc::clone(&entry.spans))
    }

    pub(super) fn insert(
        &mut self,
        path: &Path,
        theme: &str,
        language: Option<&str>,
        line: usize,
        hash: u64,
        spans: HighlightSpans,
    ) {
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        let bytes = span_bytes(&spans);
        // Owned context keys are allocated only when a new context is added.
        if !self.documents.contains_key(path) {
            self.documents
                .insert(path.to_path_buf(), FxHashMap::default());
        }
        let themes = self.documents.get_mut(path).unwrap();
        if !themes.contains_key(theme) {
            themes.insert(theme.to_owned(), Languages::default());
        }
        let languages = themes.get_mut(theme).unwrap();
        let lines = if let Some(language) = language {
            if !languages.explicit.contains_key(language) {
                languages
                    .explicit
                    .insert(language.to_owned(), Lines::default());
            }
            languages.explicit.get_mut(language).unwrap()
        } else {
            &mut languages.inferred
        };
        let entry = FragmentEntry {
            spans: Rc::new(spans),
            bytes,
            stamp,
        };
        if let Some(previous) = lines.insert((line, hash), entry) {
            self.bytes -= previous.bytes;
        } else {
            self.len += 1;
        }
        self.bytes += bytes;
        if (self.len > MAX_CACHED_LINES_PER_DOCUMENT || self.bytes > MAX_CACHED_FRAGMENT_BYTES)
            && self.len > 1
        {
            self.evict(stamp);
        }
        // A single unusually large result remains usable, even if it exceeds
        // the budget. Later rows evict it instead of accumulating beside it.
    }

    fn evict(&mut self, protected_stamp: u64) {
        let mut entries: Vec<(u64, PathBuf, String, Option<String>, (usize, u64))> =
            Vec::with_capacity(self.len);
        for (path, themes) in &self.documents {
            for (theme, languages) in themes {
                for (&key, entry) in &languages.inferred {
                    if entry.stamp != protected_stamp {
                        entries.push((entry.stamp, path.clone(), theme.clone(), None, key));
                    }
                }
                for (lang, lines) in &languages.explicit {
                    for (&key, entry) in lines {
                        if entry.stamp != protected_stamp {
                            entries.push((
                                entry.stamp,
                                path.clone(),
                                theme.clone(),
                                Some(lang.clone()),
                                key,
                            ));
                        }
                    }
                }
            }
        }
        entries.sort_unstable_by_key(|(stamp, ..)| *stamp);
        for (_, path, theme, language, key) in entries {
            if self.len <= CACHED_FRAGMENTS_AFTER_EVICTION
                && self.bytes <= CACHED_FRAGMENT_BYTES_AFTER_EVICTION
            {
                break;
            }
            if self.len <= 1 {
                break;
            }
            let Some(themes) = self.documents.get_mut(&path) else {
                continue;
            };
            let Some(languages) = themes.get_mut(&theme) else {
                continue;
            };
            let removed = match language.as_deref() {
                Some(lang) => {
                    let removed = languages
                        .explicit
                        .get_mut(lang)
                        .and_then(|l| l.remove(&key));
                    if languages.explicit.get(lang).is_some_and(Lines::is_empty) {
                        languages.explicit.remove(lang);
                    }
                    removed
                }
                None => languages.inferred.remove(&key),
            };
            if let Some(removed) = removed {
                self.len -= 1;
                self.bytes -= removed.bytes;
            }
            if languages.inferred.is_empty() && languages.explicit.is_empty() {
                themes.remove(&theme);
            }
            if themes.is_empty() {
                self.documents.remove(&path);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.documents.clear();
        self.len = 0;
        self.bytes = 0;
    }

    pub(super) fn remove_theme(&mut self, theme: &str) {
        self.documents.retain(|_, themes| {
            if let Some(languages) = themes.remove(theme) {
                self.len -= languages.len();
                self.bytes -= languages.bytes();
            }
            !themes.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual optimized memory benchmark; run alone on one idle CPU"]
    fn benchmark_memory_fragment_cache() {
        use std::time::Instant;
        let mut cache = FragmentCache::default();
        let started = Instant::now();
        for line in 0..5000 {
            let spans = (0..64)
                .map(|_| (Style::default(), "a".repeat(64)))
                .collect();
            cache.insert(
                Path::new("diff.cpp"),
                "dark",
                Some("C++"),
                line,
                line as u64,
                spans,
            );
        }
        let elapsed = started.elapsed();
        let mut retained = 0;
        for themes in cache.documents.values() {
            for languages in themes.values() {
                for lines in std::iter::once(&languages.inferred).chain(languages.explicit.values())
                {
                    for entry in lines.values() {
                        retained += entry.spans.capacity() * std::mem::size_of::<(Style, String)>()
                            + entry
                                .spans
                                .iter()
                                .map(|(_, text)| text.capacity())
                                .sum::<usize>();
                    }
                }
            }
        }
        println!(
            "5000 tokenized diff rows: {elapsed:?}; {} retained rows; {retained} retained span bytes",
            cache.len
        );
    }

    #[test]
    fn fragment_contexts_keep_paths_themes_languages_hashes_and_replacements_separate() {
        let mut cache = FragmentCache::default();
        let spans = |label: &str| vec![(crate::textmate::Style::default(), label.to_owned())];
        for path in ["first.rs", "second.rs"] {
            for theme in ["dark", "light"] {
                for language in [None, Some(""), Some("Rust"), Some("C")] {
                    for (line, hash) in [(1, 7), (1, 8), (2, 7)] {
                        cache.insert(Path::new(path), theme, language, line, hash, spans(path));
                    }
                }
            }
        }
        assert_eq!(cache.len, 48);
        let path = Path::new("first.rs");
        let old = cache.get(path, "dark", None, 1, 7).unwrap();
        assert!(Rc::ptr_eq(
            &old,
            &cache.get(path, "dark", None, 1, 7).unwrap()
        ));
        cache.insert(path, "dark", None, 1, 7, spans("changed"));
        assert_eq!(cache.len, 48);
        assert_eq!(cache.get(path, "dark", None, 1, 7).unwrap()[0].1, "changed");
        assert_eq!(
            cache.get(path, "dark", Some(""), 1, 7).unwrap()[0].1,
            "first.rs"
        );
        cache.remove_theme("dark");
        assert_eq!(cache.len, 24);
        assert!(cache.get(path, "dark", None, 1, 7).is_none());
        assert!(cache.get(path, "light", None, 1, 7).is_some());
        cache.clear();
        assert_eq!(cache.len, 0);
        assert!(cache.documents.is_empty());
    }

    #[test]
    fn fragment_cache_remains_bounded_when_many_contexts_are_opened() {
        let mut cache = FragmentCache::default();
        let total = MAX_CACHED_LINES_PER_DOCUMENT * 2 + 7;
        for i in 0..total {
            cache.insert(
                Path::new("diff.rs"),
                &format!("theme{i}"),
                Some("Rust"),
                i,
                i as u64,
                Vec::new(),
            );
            assert!(cache.len <= MAX_CACHED_LINES_PER_DOCUMENT);
            assert!(cache.documents.len() <= cache.len);
        }
        assert!(cache.len >= CACHED_FRAGMENTS_AFTER_EVICTION);
        assert!(cache.len <= MAX_CACHED_LINES_PER_DOCUMENT);
        assert_eq!(cache.documents[Path::new("diff.rs")].len(), cache.len);
        let newest = total - 1;
        assert!(
            cache
                .get(
                    Path::new("diff.rs"),
                    &format!("theme{newest}"),
                    Some("Rust"),
                    newest,
                    newest as u64
                )
                .is_some()
        );
    }

    #[test]
    fn inserting_a_batch_across_the_cache_limit_retains_the_entire_batch() {
        let mut cache = FragmentCache::default();
        let path = Path::new("large_diff.rs");
        for i in 0..MAX_CACHED_LINES_PER_DOCUMENT {
            cache.insert(path, "dark", Some("Rust"), i, i as u64, Vec::new());
        }
        let batch_start = MAX_CACHED_LINES_PER_DOCUMENT;
        let batch_len = 120;
        for i in batch_start..batch_start + batch_len {
            cache.insert(path, "dark", Some("Rust"), i, i as u64, Vec::new());
        }
        for i in batch_start..batch_start + batch_len {
            assert!(
                cache.get(path, "dark", Some("Rust"), i, i as u64).is_some(),
                "row {i} from the most recent batch must not be evicted mid-batch"
            );
        }
        assert!(cache.get(path, "dark", Some("Rust"), 0, 0).is_none());
    }

    #[test]
    fn fragment_byte_accounting_handles_replacement_and_theme_removal() {
        let mut cache = FragmentCache::default();
        let path = Path::new("memory.cpp");
        let spans = |capacity| {
            let mut text = String::with_capacity(capacity);
            text.push('x');
            vec![(Style::default(), text)]
        };
        cache.insert(path, "dark", None, 0, 1, spans(4096));
        cache.insert(path, "light", Some("C++"), 0, 1, spans(8192));
        let old = cache.get(path, "dark", None, 0, 1).unwrap();
        assert_eq!(
            cache.bytes,
            span_bytes(&old) + span_bytes(&cache.get(path, "light", Some("C++"), 0, 1).unwrap())
        );
        cache.insert(path, "dark", None, 0, 1, spans(32));
        assert_eq!(cache.len, 2);
        cache.remove_theme("light");
        assert_eq!(cache.len, 1);
        assert_eq!(
            cache.bytes,
            span_bytes(&cache.get(path, "dark", None, 0, 1).unwrap())
        );
        // Published rows stay valid even when the cache evicts/replaces them.
        assert_eq!(old[0].1, "x");
        assert!(old[0].1.capacity() >= 4096);
        cache.clear();
        assert_eq!(cache.bytes, 0);
    }

    #[test]
    fn wide_fragment_rows_obey_a_byte_budget_instead_of_only_a_row_count() {
        let path = Path::new("wide.cpp");
        let mut cache = FragmentCache::default();
        for line in 0..1000 {
            cache.insert(
                path,
                "dark",
                None,
                line,
                line as u64,
                vec![(Style::default(), "a".repeat(16 * 1024))],
            );
            assert!(cache.bytes <= MAX_CACHED_FRAGMENT_BYTES);
            assert!(cache.get(path, "dark", None, line, line as u64).is_some());
        }
        assert!(cache.len < 1000);
        assert_eq!(
            cache.bytes,
            cache
                .documents
                .values()
                .flat_map(|themes| themes.values())
                .map(Languages::bytes)
                .sum::<usize>()
        );
    }

    #[test]
    fn replacing_a_full_fragment_cache_does_not_clear_unrelated_rows() {
        let path = Path::new("replace.cpp");
        let mut cache = FragmentCache::default();
        for line in 0..MAX_CACHED_LINES_PER_DOCUMENT {
            cache.insert(path, "dark", None, line, line as u64, Vec::new());
        }
        cache.insert(
            path,
            "dark",
            None,
            0,
            0,
            vec![(Style::default(), "changed".into())],
        );
        assert_eq!(cache.len, MAX_CACHED_LINES_PER_DOCUMENT);
        assert!(cache.get(path, "dark", None, 1, 1).is_some());
    }

    #[test]
    #[ignore = "manual optimized-profile borrowed fragment lookup benchmark"]
    fn benchmark_borrowed_fragment_lookup() {
        use std::{hint::black_box, time::Instant};
        let path = Path::new("C:/workspace/project/src/nested/a-very-long-comparison-name.cpp");
        let mut cache = FragmentCache::default();
        let mut reference = FxHashMap::default();
        for line in 0..5000 {
            cache.insert(
                path,
                "Default Dark Modern",
                Some("C++"),
                line,
                line as u64,
                Vec::new(),
            );
            reference.insert(
                (
                    path.to_path_buf(),
                    "Default Dark Modern".to_owned(),
                    Some("C++".to_owned()),
                    line,
                    line as u64,
                ),
                Rc::new(Vec::<()>::new()),
            );
        }
        let mut samples = [Vec::new(), Vec::new()];
        for round in 0..7 {
            for borrowed in [round % 2 == 0, round % 2 != 0] {
                let start = Instant::now();
                for step in 0..100_000 {
                    let line = step % 5000;
                    if borrowed {
                        black_box(cache.get(
                            black_box(path),
                            "Default Dark Modern",
                            Some("C++"),
                            line,
                            line as u64,
                        ));
                    } else {
                        black_box(
                            reference
                                .get(&(
                                    black_box(path).to_path_buf(),
                                    "Default Dark Modern".to_owned(),
                                    Some("C++".to_owned()),
                                    line,
                                    line as u64,
                                ))
                                .cloned(),
                        );
                    }
                }
                samples[usize::from(borrowed)].push(start.elapsed() / 100_000);
            }
        }
        for sample in &mut samples {
            sample.sort();
        }
        eprintln!(
            "fragment lookup allocated={:?} borrowed={:?}",
            samples[0][3], samples[1][3]
        );
    }
}
