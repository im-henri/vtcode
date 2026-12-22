use super::*;
use std::fs;

#[test]
fn remote_language_sources_resolve_lists_on_the_host_and_keep_exact_view_keys() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for subdir in ["rtl #1", "lists", "build"] {
        fs::create_dir(root.join(subdir)).unwrap();
    }
    let top = root.join("rtl #1/top.sv");
    fs::write(&top, "module top; endmodule").unwrap();
    fs::write(root.join("rtl #1/α %.sv"), "module child; endmodule").unwrap();
    fs::write(root.join("build/ignored.sv"), "module ignored; endmodule").unwrap();
    fs::write(root.join(".hidden.sv"), "hidden").unwrap();
    fs::write(root.join("unrelated.v"), "unrelated").unwrap();
    fs::write(
        root.join("lists/chip.f"),
        format!(
            "{}\n../rtl #1/α %.sv\n../rtl #1/top.sv\n../../outside.sv\n",
            top.display()
        ),
    )
    .unwrap();
    fs::write(root.join("near.f"), "rtl #1/top.sv\n").unwrap();
    let remote = workspace::Workspace::new(super::super::tests::connection(
        root,
        Default::default(),
        Default::default(),
    ));
    let cancel = CancellationToken::new();
    let key = |name| remote.target_key(name).unwrap();
    let patterns = ["*.sv".to_string()];
    let top = key("rtl #1/top.sv");
    let child = key("rtl #1/α %.sv");
    let choices = remote
        .language_choices(&top, &["*.f".into()], &cancel)
        .unwrap();
    assert!(choices.contains(&Choice::Folder(remote.view_root.clone())));
    assert!(choices.contains(&Choice::List(key("near.f"))));
    let list = remote
        .language_project(
            Choice::List(key("lists/chip.f")),
            Some(&top),
            &patterns,
            false,
            &cancel,
        )
        .unwrap()
        .unwrap();
    assert_eq!(list.paths, [top.clone(), child.clone()]);
    assert_eq!(list.skipped, 1);
    assert!(!list.relocated);
    let folder = remote
        .language_project(
            Choice::Folder(remote.view_root.clone()),
            None,
            &patterns,
            true,
            &cancel,
        )
        .unwrap()
        .unwrap();
    assert_eq!(folder.paths.len(), 2);
    assert!(folder.paths.contains(&top) && folder.paths.contains(&child));
    let sources = remote
        .language_sources(
            list.paths.iter().map(PathBuf::as_path),
            &patterns,
            MAX_INDEX,
            &cancel,
        )
        .unwrap();
    assert!(
        matches!(&sources[..], [Source::Text(a), Source::Text(b)] if a.contains("top") && b.contains("child"))
    );
    assert!(
        remote
            .language_project(
                Choice::Folder(root.to_owned()),
                None,
                &patterns,
                true,
                &cancel
            )
            .is_err()
    );
}

#[test]
fn language_reads_enforce_workspace_limits_and_cancellation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("a.sv"), "abcd").unwrap();
    fs::write(root.join("b.sv"), "other").unwrap();
    fs::write(root.join(".secret.sv"), "secret").unwrap();
    fs::write(root.join("data.sv"), b"\0binary").unwrap();
    let cancel = CancellationToken::new();
    let read = |paths| Query::Read {
        paths,
        patterns: vec!["*.sv".into()],
        budget: 10,
    };
    let paths = ["a.sv", ".secret.sv", "data.sv", "b.sv", "a.sv", "absent.sv"]
        .map(|name| RemotePath::new(name.as_bytes().to_vec()).unwrap());
    let Reply::Sources(sources) = execute(root, read(paths.to_vec()), &cancel).unwrap() else {
        panic!()
    };
    assert!(matches!(
        &sources[..],
        [
            Source::Text(_),
            Source::Missing,
            Source::Skipped,
            Source::Text(_),
            Source::Skipped,
            Source::Missing
        ]
    ));
    assert!(
        execute(
            root,
            read(vec![RemotePath::absolute(b"/outside.sv").unwrap()]),
            &cancel
        )
        .is_err()
    );
    assert!(execute(root, read(vec![paths[0].clone(); BATCH + 1]), &cancel).is_err());
    cancel.cancel();
    assert_eq!(
        execute(root, read(paths.to_vec()), &cancel)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn related_sources_arrive_in_one_round_trip_with_exact_view_keys() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (path, text) in [
        ("app #1/Makefile", "CFLAGS = -Iinc\n"),
        ("app #1/inc/\u{3b1} %.h", "int run(void);\n"),
        (
            "app #1/src/main.c",
            "#include \"\u{3b1} %.h\"\nint main(void) { return run(); }\n",
        ),
        ("app #1/src/run.c", "int run(void)\n{\n    return 0;\n}\n"),
        ("other/src/run.c", "int run(void) { return 1; }\n"),
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), text).unwrap();
    }
    let remote = workspace::Workspace::new(super::super::tests::connection(
        root,
        Default::default(),
        Default::default(),
    ));
    let cancel = CancellationToken::new();
    let key = |name| remote.target_key(name).unwrap();
    let mut ask = Ask {
        focus: Some(key("app #1/src/main.c")),
        seeds: vec![Seed {
            path: key("app #1/src/main.c"),
            includes: vec!["\"\u{3b1} %.h".into()],
        }],
        patterns: vec!["*.c".into(), "*.h".into()],
        budget: 1 << 20,
        patience: 10_000,
        ..Ask::default()
    };
    let answer = remote.language_related(&ask, &cancel).unwrap();
    let scope = &answer.roots[answer.scope.unwrap() as usize];
    assert_eq!(scope.path, key("app #1"));
    let sent: Vec<_> = answer.files.iter().filter(|f| f.text.is_some()).collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].path, key("app #1/inc/\u{3b1} %.h"));
    ask.search = Some(Search {
        look: related::Look::Definitions,
        words: vec!["run".into()],
    });
    let answer = remote.language_related(&ask, &cancel).unwrap();
    assert_eq!(answer.matched, [key("app #1/src/run.c")]);
    cancel.cancel();
    assert!(remote.language_related(&ask, &cancel).is_err());
}

/// A client with many sources must not list them all again for each question.
#[test]
fn questions_build_on_what_the_last_reply_brought() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("Makefile", "");
    write("main.c", "#include \"a.h\"\n#include \"b.h\"\n");
    write("a.h", "int a;\n");
    write("b.h", "int b;\n");
    write("use.c", "int x = a;\n");
    let remote = workspace::Workspace::new(super::super::tests::connection(
        root,
        Default::default(),
        Default::default(),
    ));
    let cancel = CancellationToken::new();
    let key = |name| remote.target_key(name).unwrap();
    let mut ask = Ask {
        focus: Some(key("main.c")),
        seeds: vec![Seed {
            path: key("main.c"),
            includes: vec!["\"a.h".into(), "\"b.h".into()],
        }],
        patterns: vec!["*.c".into(), "*.h".into()],
        budget: 1 << 20,
        patience: 10_000,
        ..Ask::default()
    };
    let texts = |ask: &Ask| {
        let answer = remote.language_related(ask, &cancel).unwrap();
        let mut sent: Vec<_> = answer
            .files
            .into_iter()
            .filter(|f| f.text.is_some())
            .collect();
        sent.sort_by(|a, b| a.path.cmp(&b.path));
        (sent, answer.matched)
    };
    let left = |ask: &Ask| {
        let have = ask
            .have
            .iter()
            .map(|(p, h)| (remote.remote_path(p).unwrap(), (h.stamp, h.links)))
            .collect();
        let kept = remote.language_kept.lock().unwrap();
        let (changed, lost) = kept.front().unwrap().difference(&have);
        changed.len() + lost.len()
    };
    let load = |ask: &mut Ask, sent: Vec<Found>| {
        for file in sent {
            ask.have.retain(|(p, _)| *p != file.path);
            let held = Held {
                stamp: file.stamp,
                links: file.links_hash,
            };
            ask.have.push((file.path, held));
        }
    };
    let (sent, _) = texts(&ask);
    assert_eq!(sent.len(), 2);
    load(&mut ask, sent);
    assert_eq!(left(&ask), 0, "nothing needs to be listed");
    assert!(texts(&ask).0.is_empty());

    // What a search matched is not listed either.
    ask.search = Some(Search {
        look: related::Look::Uses,
        words: vec!["a".into()],
    });
    let (sent, matched) = texts(&ask);
    assert!(matched.contains(&key("use.c")));
    load(&mut ask, sent);
    assert_eq!(left(&ask), 0);
    ask.search = None;
    ask.starts = matched;
    assert!(texts(&ask).0.is_empty());
    ask.starts.clear();

    // The client dropped a source, and one changed on disk.
    ask.have.retain(|(p, _)| *p != key("b.h"));
    write("a.h", "int a, more;\n");
    ask.fresh = true;
    let (sent, _) = texts(&ask);
    let paths: Vec<_> = sent.iter().map(|f| f.path.clone()).collect();
    assert_eq!(paths, [key("a.h"), key("b.h")]);
    load(&mut ask, sent);

    // A restarted host asks for the whole list.
    HOST_KEPT.lock().unwrap().clear();
    assert!(texts(&ask).0.is_empty());
    assert_eq!(left(&ask), 0);
}
