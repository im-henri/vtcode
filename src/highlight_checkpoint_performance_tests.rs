use super::*;

#[test]
fn scrolling_extends_preview_context_without_seeding_exact_checkpoints() {
    let mut highlighter = Highlighter::new();
    let (syntaxes, themes) = highlighter.shared_sets();
    let path = Path::new("scroll.rs");
    let mut rope =
        Rope::from_str(&("let a = 1;\n".repeat(300) + "/* open\n" + &"let a = 1;\n".repeat(120)));
    let job = highlighter
        .prepare_job(&rope, path, 1, None, 300..350, None, "dark-plus")
        .unwrap();
    let preview = highlighter.prepare_provisional_job(&job, &rope).unwrap();
    assert!(highlighter.apply_batch(preview.run(&rope, &syntaxes, &themes, || false)));
    let job = highlighter
        .prepare_job(&rope, path, 1, None, 330..380, None, "dark-plus")
        .unwrap();
    assert_eq!(job.parse_start, 0);
    let preview = highlighter.prepare_provisional_job(&job, &rope).unwrap();
    assert_eq!(preview.parse_start, 350);
    let batch = preview.run(&rope, &syntaxes, &themes, || false);
    assert_eq!(batch.entries.len(), 30);
    assert!(
        batch
            .entries
            .iter()
            .all(|entry| !entry.comment_ranges.is_empty())
    );
    assert!(highlighter.apply_batch(batch));
    // No preview may jump over missing rows when scrolling back.
    let back = highlighter
        .prepare_job(&rope, path, 1, None, 290..390, None, "dark-plus")
        .unwrap();
    let preview = highlighter.prepare_provisional_job(&back, &rope).unwrap();
    assert_eq!(preview.parse_start, 290);
    let reverse = highlighter
        .prepare_job(&rope, path, 1, None, 270..340, None, "dark-plus")
        .unwrap();
    let preview = highlighter
        .prepare_provisional_job(&reverse, &rope)
        .unwrap();
    assert_eq!(preview.missing, 270..300);
    assert_eq!(
        preview
            .run(&rope, &syntaxes, &themes, || false)
            .entries
            .len(),
        30
    );
    rope.insert(0, "// edited\n");
    let changed = highlighter
        .prepare_job(&rope, path, 2, Some((0, 1)), 350..400, None, "dark-plus")
        .unwrap();
    assert!(highlighter.documents[path].preview_end.is_none());
    assert_eq!(
        highlighter
            .prepare_provisional_job(&changed, &rope)
            .unwrap()
            .parse_start,
        350
    );
}

#[test]
fn scrolling_up_only_highlights_new_rows_and_keeps_the_whole_viewport_cached() {
    let mut highlighter = Highlighter::new();
    let (syntaxes, themes) = highlighter.shared_sets();
    let path = Path::new("up.rs");
    let rope = Rope::from_str(&"let a = 1;\r\n".repeat(200));
    let job = highlighter
        .prepare_job(&rope, path, 1, None, 60..160, None, "dark-plus")
        .unwrap();
    assert!(highlighter.apply_batch(job.run(&rope, &syntaxes, &themes, || false)));
    let reverse = highlighter
        .prepare_job(&rope, path, 1, None, 30..130, None, "dark-plus")
        .unwrap();
    let batch = reverse.run(&rope, &syntaxes, &themes, || false);
    assert_eq!(batch.parsed_to, 60);
    assert_eq!(batch.entries.len(), 30);
    assert_eq!(batch.visible, 30..130);
    assert!(highlighter.apply_batch(batch));
    assert!(
        highlighter
            .prepare_job(&rope, path, 1, None, 30..160, None, "dark-plus")
            .is_none()
    );
}

#[test]
fn wide_rows_get_a_preview_and_publish_the_screen_before_lookahead() {
    let mut highlighter = Highlighter::new();
    let (syntaxes, themes) = highlighter.shared_sets();
    let path = Path::new("wide.rs");
    let rope = Rope::from_str(
        &(format!("// {}\n", "a".repeat(1000)).repeat(50) + "/*\n" + &"let a = 1;\n".repeat(30)),
    );
    let job = highlighter
        .prepare_job(&rope, path, 1, None, 50..80, None, "dark-plus")
        .unwrap();
    let preview = highlighter.prepare_provisional_job(&job, &rope).unwrap();
    let mut batches = Vec::new();
    let mut first = true;
    preview.run_for_viewport(
        &rope,
        &syntaxes,
        &themes,
        70,
        || {
            // Simulate a slow grammar without relying on the speed of this machine.
            if std::mem::take(&mut first) {
                std::thread::sleep(Duration::from_millis(12));
            }
            false
        },
        |batch| batches.push(batch),
    );
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].entries.len(), 20);
    assert_eq!(batches[0].parsed_to, 70);
    assert_eq!(batches[1].entries.len(), 10);
    assert_eq!(batches[1].entries[0].line, 70);
    assert!(!batches[1].entries[0].comment_ranges.is_empty());
    for batch in batches {
        assert!(highlighter.apply_batch(batch));
    }
    assert!(highlighter.apply_batch(job.run_with_budget(
        &rope,
        &syntaxes,
        &themes,
        &mut || false,
        Duration::MAX
    )));
    assert!(highlighter.documents[path].preview_end.is_none());
    assert!(
        highlighter
            .prepare_job(&rope, path, 1, None, 50..80, None, "dark-plus")
            .is_none()
    );
}

#[test]
#[ignore = "manual large document syntax latency benchmark"]
fn benchmark_large_document_highlighting() {
    let mut highlighter = Highlighter::new();
    let (syntaxes, themes) = highlighter.shared_sets();
    let cpp: String = (0..100_000)
        .map(|i| format!("    auto result_{i} = items[{i}].value() + 42; // item\n"))
        .collect();
    for (name, source) in [
        ("unique.cpp", cpp),
        (
            "repeated.cpp",
            "    auto result = items[i].value() + 42; // item\n".repeat(100_000),
        ),
        ("editor.rs", include_str!("editor.rs").repeat(30)),
        (
            "wide.json",
            format!("[{}0]\n", "1234, ".repeat(600)).repeat(4000),
        ),
    ] {
        let rope = Rope::from_str(&source);
        let path = Path::new(name);
        let start = rope.len_lines() - 150;
        let before = Instant::now();
        let first = highlighter
            .prepare_job(&rope, path, 1, None, 0..75, None, "dark-plus")
            .unwrap();
        let syntax = first.syntax_name.clone();
        let mut open = None;
        first.run_for_viewport(
            &rope,
            &syntaxes,
            &themes,
            50,
            || false,
            |batch| {
                assert!(highlighter.apply_batch(batch));
                open.get_or_insert_with(|| before.elapsed());
            },
        );
        let open = open.unwrap();
        let before = Instant::now();
        let job = highlighter
            .prepare_job(&rope, path, 1, None, start..start + 100, None, "dark-plus")
            .unwrap();
        let preview = highlighter.prepare_provisional_job(&job, &rope).unwrap();
        let mut jump = None;
        preview.run_for_viewport(
            &rope,
            &syntaxes,
            &themes,
            start + 75,
            || false,
            |batch| {
                assert!(highlighter.apply_batch(batch));
                jump.get_or_insert_with(|| before.elapsed());
            },
        );
        let jump = jump.unwrap();
        let before = Instant::now();
        let scrolled = highlighter
            .prepare_job(
                &rope,
                path,
                1,
                None,
                start + 30..start + 130,
                None,
                "dark-plus",
            )
            .unwrap();
        let preview = highlighter
            .prepare_provisional_job(&scrolled, &rope)
            .unwrap();
        assert_eq!(preview.parse_start, start + 100);
        assert!(highlighter.apply_batch(preview.run(&rope, &syntaxes, &themes, || false)));
        let scroll = before.elapsed();
        let before = Instant::now();
        let mut next = Some(job);
        let mut slices = 0;
        while let Some(job) = next {
            let batch = job.run(&rope, &syntaxes, &themes, || false);
            assert!(highlighter.apply_batch(batch));
            slices += 1;
            next = highlighter.prepare_job(
                &rope,
                path,
                1,
                None,
                start..start + 100,
                None,
                "dark-plus",
            );
            if before.elapsed() > Duration::from_secs(30) {
                break;
            }
        }
        eprintln!(
            "{name} ({syntax}, {} lines): open {open:?}, jump preview {jump:?}, scroll {scroll:?}, exact {:?}, {slices} slices, complete={}",
            rope.len_lines(),
            before.elapsed(),
            next.is_none()
        );
    }
}

#[test]
fn prepared_workers_preserve_grammar_identity_when_names_are_duplicated() {
    let mut highlighter = Highlighter::new();
    let mut builder = highlighter.syntax_set.as_ref().clone().into_builder();
    builder.add(crate::textmate_grammar::parse_source(br#"{"name":"Rust","scopeName":"source.different-rust","fileTypes":["different-rust"],"patterns":[{"match":"magic","name":"keyword.control.rust"}]}"#,"Rust").unwrap());
    highlighter.syntax_set = Arc::new(builder.build().unwrap());
    highlighter.registry_generation += 1;
    let rope = Rope::from_str("let magic = 123;\n");
    let path = Path::new("ordinary.rs");
    let job = highlighter
        .prepare_job(&rope, path, 0, None, 0..1, None, "dark-plus")
        .unwrap();
    let (syntaxes, themes) = highlighter.shared_sets();
    assert!(!std::ptr::eq(
        &syntaxes.syntaxes()[job.syntax_index],
        syntaxes.find_syntax_by_name("Rust").unwrap()
    ));
    let expected = Highlighter::highlight_line_static_pub(
        "let magic = 123;\n",
        Some(path),
        None,
        "dark-plus",
        &syntaxes,
        &themes,
    );
    let batch = job.run(&rope, &syntaxes, &themes, || false);
    assert_eq!(batch.entries[0].spans, expected);
}

#[test]
fn detection_reuse_preserves_shebang_changes_context_switches_and_reopens() {
    let mut highlighter = Highlighter::new();
    let path = Path::new("extensionless-script");
    let mut rope = Rope::from_str("#!/usr/bin/env python3\nvalue = 123\n");
    let initial = highlighter
        .prepare_job(&rope, path, 0, None, 0..2, None, "dark-plus")
        .unwrap();
    let original_name = initial.syntax_name.clone();
    rope.insert(rope.line_to_char(1), "# comment\n");
    let edited = highlighter
        .prepare_job(&rope, path, 1, Some((1, 2)), 0..3, None, "dark-plus")
        .unwrap();
    assert_eq!(edited.syntax_name, original_name);
    assert_eq!(edited.first_line, initial.first_line);
    let exact = select_syntax(
        &highlighter.syntax_set,
        Some(path),
        None,
        &edited.first_line,
    );
    assert_eq!(edited.syntax_name, exact.name);

    let next = Rope::from_str("#!/bin/bash\necho hello\n");
    let changed = highlighter
        .prepare_job(&next, path, 2, Some((0, 0)), 0..2, None, "dark-plus")
        .unwrap();
    let expected = select_syntax(&highlighter.syntax_set, Some(path), None, "#!/bin/bash\n");
    assert_eq!(changed.syntax_name, expected.name);
    assert_eq!(changed.first_line.as_ref(), "#!/bin/bash\n");
    assert_ne!(changed.syntax_name, original_name);
    let language = highlighter
        .prepare_job(&next, path, 2, None, 0..2, Some("Rust"), "dark-plus")
        .unwrap();
    assert_eq!(language.syntax_name, "Rust");
    let reopened = highlighter
        .prepare_job(&rope, path, 0, Some((0, 2)), 0..2, None, "dark-plus")
        .unwrap();
    assert_eq!(reopened.syntax_name, original_name);
    assert_eq!(reopened.first_line, initial.first_line);
}

#[test]
fn warm_viewports_still_restart_for_registry_theme_language_and_document_changes() {
    let mut highlighter = Highlighter::new();
    let rope = Rope::from_str("let value = 123;\n");
    let path = Path::new("warm.rs");
    let (syntaxes, themes) = highlighter.shared_sets();
    let job = highlighter
        .prepare_job(&rope, path, 0, None, 0..1, None, "dark-plus")
        .unwrap();
    assert!(highlighter.apply_batch(job.run(&rope, &syntaxes, &themes, || false)));
    for _ in 0..3 {
        assert!(
            highlighter
                .prepare_job(&rope, path, 0, None, 0..1, None, "dark-plus")
                .is_none()
        );
    }
    // Model a registry replacement that now associates this path differently.
    // The generation guard must force selection before accepting cached spans.
    highlighter.registry_generation += 1;
    highlighter.documents.get_mut(path).unwrap().syntax_name = "Plain Text".into();
    let refreshed = highlighter
        .prepare_job(&rope, path, 0, None, 0..1, None, "dark-plus")
        .unwrap();
    assert_eq!(refreshed.syntax_name, "Rust");
    assert!(highlighter.apply_batch(refreshed.run(&rope, &syntaxes, &themes, || false)));
    assert!(
        highlighter
            .prepare_job(&rope, path, 0, None, 0..1, None, "monokai")
            .is_some()
    );
    assert!(
        highlighter
            .prepare_job(&rope, path, 0, None, 0..1, Some("Python"), "dark-plus")
            .is_some()
    );
    assert!(
        highlighter
            .prepare_job(&rope, path, 1, Some((0, 0)), 0..1, None, "dark-plus")
            .is_some()
    );
    assert!(
        highlighter
            .prepare_job(&rope, path, 1, Some((0, 0)), 0..1, None, "dark-plus")
            .is_some()
    );
}

fn original_warm_viewport_prepare(
    highlighter: &mut Highlighter,
    rope: &Rope,
    path: &Path,
    visible: Range<usize>,
) {
    highlighter.use_counter = highlighter.use_counter.wrapping_add(1);
    let line = rope.line(0);
    let mut first = line
        .slice(..line.len_chars().min(MAX_SYNTAX_DETECTION_CHARS))
        .to_string();
    Highlighter::normalize_line_for_highlighting(&mut first);
    let name = select_syntax(&highlighter.syntax_set, Some(path), None, &first)
        .name
        .clone();
    let cache = highlighter.documents.get_mut(path).unwrap();
    assert!(cache.context_matches("dark-plus", None, &name));
    cache.last_used = highlighter.use_counter;
    assert!(visible.into_iter().all(|line| {
        cache
            .lines
            .get(&line)
            .is_some_and(|entry| entry.version == 0 && entry.authoritative)
    }));
    std::hint::black_box(first);
}

#[test]
#[ignore = "manual release warmed syntax scheduling benchmark"]
fn benchmark_warm_syntax_job_preparation() {
    let mut highlighter = Highlighter::new();
    let path = Path::new("extensionless-script");
    let source = format!(
        "#!/usr/bin/env python3 {}\n{}",
        "x".repeat(4_096),
        "value = 123\n".repeat(80)
    );
    let rope = Rope::from_str(&source);
    let (syntaxes, themes) = highlighter.shared_sets();
    let job = highlighter
        .prepare_job(&rope, path, 0, None, 1..61, None, "dark-plus")
        .unwrap();
    assert!(highlighter.apply_batch(job.run_with_budget(
        &rope,
        &syntaxes,
        &themes,
        &mut || false,
        Duration::from_secs(10)
    )));
    let mut before = Vec::new();
    let mut after = Vec::new();
    for sample in 0..7 {
        for optimized in [sample % 2 == 0, sample % 2 != 0] {
            let started = Instant::now();
            for _ in 0..1_000 {
                if optimized {
                    assert!(
                        highlighter
                            .prepare_job(&rope, path, 0, None, 1..61, None, "dark-plus")
                            .is_none()
                    );
                } else {
                    original_warm_viewport_prepare(&mut highlighter, &rope, path, 1..61);
                }
            }
            let elapsed = started.elapsed();
            if optimized {
                after.push(elapsed);
            } else {
                before.push(elapsed);
            }
        }
    }
    before.sort();
    after.sort();
    eprintln!(
        "1,000 warm 60-line syntax schedules: original {:?}, reused {:?}",
        before[3], after[3]
    );
}

#[test]
fn job_preparation_shares_suffix_states_and_workers_keep_them_immutable() {
    let mut highlighter = Highlighter::new();
    let path = Path::new("shared-checkpoints.rs");
    let rope = Rope::from_str(&"let value = 123;\n".repeat(2_050));
    let (syntax, themes) = highlighter.shared_sets();
    let initial = highlighter
        .prepare_job(&rope, path, 0, None, 0..rope.len_lines(), None, "dark-plus")
        .unwrap();
    let batch = initial.run_with_budget(
        &rope,
        &syntax,
        &themes,
        &mut || false,
        Duration::from_secs(10),
    );
    assert!(highlighter.apply_batch(batch));

    let original = Arc::clone(&highlighter.documents[path].checkpoints[&256].state);
    let original_state = original.as_ref().clone();
    let mut edited = rope.clone();
    edited.insert(edited.line_to_char(300), "// new line\n");
    let job = highlighter
        .prepare_job(
            &edited,
            path,
            1,
            Some((300, 301)),
            290..540,
            None,
            "dark-plus",
        )
        .unwrap();
    assert_eq!(
        job.parse_start,
        300 / CHECKPOINT_INTERVAL * CHECKPOINT_INTERVAL
    );
    assert!(Arc::ptr_eq(job.start_state.as_ref().unwrap(), &original));
    assert!(!job.stale_checkpoints.is_empty());
    assert!(
        job.stale_checkpoints
            .iter()
            .all(|(line, _)| *line <= job.visible.end),
        "checkpoint snapshots are limited to the reachable worker slice"
    );
    for (line, checkpoint) in &job.stale_checkpoints {
        assert!(Arc::ptr_eq(
            &checkpoint.state,
            &highlighter.documents[path].checkpoints[line].state
        ));
    }
    let cloned = job.clone();
    for (original, copy) in job.stale_checkpoints.iter().zip(&cloned.stale_checkpoints) {
        assert!(Arc::ptr_eq(&original.1.state, &copy.1.state));
    }
    let batch = job.run_with_budget(
        &edited,
        &syntax,
        &themes,
        &mut || false,
        Duration::from_secs(10),
    );
    // The first old checkpoint after the edit, one line lower.
    assert_eq!(
        batch.converged_at,
        Some((300 / CHECKPOINT_INTERVAL + 1) * CHECKPOINT_INTERVAL + 1)
    );
    assert_eq!(original.as_ref(), &original_state);
    assert!(highlighter.apply_batch(batch));
}

#[test]
#[ignore = "comparative release UI checkpoint snapshot benchmark"]
fn benchmark_shared_syntax_checkpoint_snapshots() {
    let highlighter = Highlighter::new();
    let (syntaxes, themes) = highlighter.shared_sets();
    let syntax = syntaxes.find_syntax_by_extension("rs").unwrap();
    let theme = select_theme(&themes, "dark-plus").unwrap();
    let mut state = TextMateState::new(syntax, theme);
    state.line(&("{".repeat(64) + "\n"), false, &mut Vec::new());
    let state = Arc::new(state);
    for count in [256, 4_096] {
        let checkpoints: Vec<_> = (0..count)
            .map(|line| {
                (
                    line * CHECKPOINT_INTERVAL,
                    CachedCheckpoint {
                        version: 0,
                        state: Arc::clone(&state),
                        coordinate_origin: (line * CHECKPOINT_INTERVAL) as i128,
                    },
                )
            })
            .collect();
        let mut deep = Vec::new();
        let mut shared = Vec::new();
        for sample in 0..9 {
            for reuse in [sample % 2 == 0, sample % 2 != 0] {
                let started = Instant::now();
                let elapsed = if reuse {
                    let snapshots: Vec<_> = checkpoints
                        .iter()
                        .map(|(line, checkpoint)| (*line, checkpoint.clone()))
                        .collect();
                    let elapsed = started.elapsed();
                    std::hint::black_box(&snapshots);
                    assert_eq!(snapshots.len(), count);
                    assert!(Arc::ptr_eq(&snapshots[count - 1].1.state, &state));
                    elapsed
                } else {
                    // Original suffix snapshot contents, including a deep
                    // mutable TextMateState clone for every retained checkpoint.
                    let snapshots: Vec<_> = checkpoints
                        .iter()
                        .map(|(line, checkpoint)| {
                            (
                                *line,
                                checkpoint.version,
                                checkpoint.line_offset(*line),
                                checkpoint.state.as_ref().clone(),
                            )
                        })
                        .collect();
                    let elapsed = started.elapsed();
                    std::hint::black_box(&snapshots);
                    assert_eq!(snapshots[count - 1].3, *state);
                    elapsed
                };
                if reuse {
                    shared.push(elapsed);
                } else {
                    deep.push(elapsed);
                }
            }
        }
        deep.sort_unstable();
        shared.sort_unstable();
        eprintln!(
            "{count} suffix checkpoints: deep {:?}, shared {:?}",
            deep[4], shared[4]
        );
    }
}

#[test]
fn checkpoint_prefetch_makes_far_jumps_resume_nearby_with_exact_colors() {
    let mut highlighter = Highlighter::new();
    let path = Path::new("prefetch.rs");
    // Multiline comments and strings make the parser state matter.
    let source = "fn f() { let s = \"x\"; }\n/* open\n still comment */\nlet r = r#\"raw\n\"#;\n"
        .repeat(1_000);
    let rope = Rope::from_str(&source);
    let (syntaxes, themes) = highlighter.shared_sets();
    let job = highlighter
        .prepare_job(&rope, path, 1, None, 0..60, None, "dark-plus")
        .unwrap();
    assert!(highlighter.apply_batch(job.run(&rope, &syntaxes, &themes, || false)));
    let mut slices = 0;
    while let Some(job) = highlighter.prepare_prefetch_job(&rope, path, 1, None, "dark-plus") {
        assert!(job.prefetch);
        assert!(highlighter.apply_batch(job.run_with_budget(
            &rope,
            &syntaxes,
            &themes,
            &mut || false,
            Duration::MAX
        )));
        slices += 1;
        assert!(slices < 10, "prefetch must finish");
    }
    assert!(slices > 0);
    // The viewport stays warm and a jump to the end resumes from a nearby checkpoint.
    assert!(
        highlighter
            .prepare_job(&rope, path, 1, None, 0..60, None, "dark-plus")
            .is_none()
    );
    let end = rope.len_lines();
    let far = highlighter
        .prepare_job(&rope, path, 1, None, end - 60..end, None, "dark-plus")
        .unwrap();
    assert!(
        far.visible.start - far.parse_start <= CHECKPOINT_INTERVAL,
        "{} -> {}",
        far.parse_start,
        far.visible.start
    );
    let resumed = far.run(&rope, &syntaxes, &themes, || false);
    let mut fresh = Highlighter::new();
    let reference = fresh
        .prepare_job(&rope, path, 1, None, end - 60..end, None, "dark-plus")
        .unwrap();
    assert_eq!(reference.parse_start, 0);
    let reference =
        reference.run_with_budget(&rope, &syntaxes, &themes, &mut || false, Duration::MAX);
    // Prefetch already rendered the final row. Verify the resumed worker
    // leaves it alone and the combined viewport matches a fresh parse.
    assert_eq!(resumed.parsed_to, end - 1);
    assert_eq!(resumed.entries.len(), 59);
    assert_eq!(reference.entries.len(), 60);
    for (actual, expected) in resumed.entries.iter().zip(&reference.entries) {
        assert_eq!(actual.line, expected.line);
        assert_eq!(actual.spans, expected.spans);
    }
    let (last, _) = highlighter
        .highlighted_line_by_index_if_cached(end - 1, Some(path), None, "dark-plus", 1)
        .unwrap();
    assert_eq!(*last, reference.entries.last().unwrap().spans);
    // After an edit, the pass repairs stale checkpoints and converges again.
    let mut edited = rope.clone();
    edited.insert(edited.line_to_char(10), "let added = 1;\n");
    let job = highlighter
        .prepare_job(&edited, path, 2, Some((10, 11)), 0..60, None, "dark-plus")
        .unwrap();
    assert!(highlighter.apply_batch(job.run(&edited, &syntaxes, &themes, || false)));
    let mut repairs = 0;
    while let Some(job) = highlighter.prepare_prefetch_job(&edited, path, 2, None, "dark-plus") {
        assert!(highlighter.apply_batch(job.run_with_budget(
            &edited,
            &syntaxes,
            &themes,
            &mut || false,
            Duration::MAX
        )));
        repairs += 1;
        assert!(repairs < 10);
    }
    assert!(highlighter.document_state_converged(path, 2));
    let end = edited.len_lines();
    let far = highlighter
        .prepare_job(&edited, path, 2, None, end - 60..end, None, "dark-plus")
        .unwrap();
    assert!(far.visible.start - far.parse_start <= CHECKPOINT_INTERVAL);
}
