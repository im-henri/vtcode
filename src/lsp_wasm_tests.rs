//! The Wasm language worker against small guests: trap recovery, pull
//! diagnostics, settings files and the fuel import.
use crate::{app::App, app::Tab, editor::Editor};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn wait(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        app.lsp_manager.poll();
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timeout waiting for {what}: {:?}",
            app.lsp_manager.startup_errors
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open(app: &mut App, path: &Path) {
    let text = std::fs::read_to_string(path).unwrap();
    open_text(app, path, &text);
}

fn open_text(app: &mut App, path: &Path, text: &str) {
    let mut ed = Editor::test_with_text(text);
    ed.file_path = Some(path.to_owned());
    app.lsp_manager
        .sync_document(path, ed.content_version, ed.rope.clone());
    app.tabs.push(Tab::new_file(ed));
    app.active_tab = app.tabs.len() - 1;
}

#[track_caller]
fn hover(app: &mut App, path: &Path) -> Option<String> {
    let start = Instant::now();
    while !app.lsp_manager.request_hover(path, 0, 0) {
        app.lsp_manager.poll();
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "hover never sent"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let start = Instant::now();
    while app.lsp_manager.active_hover_id.is_some() && app.lsp_manager.hover_content.is_none() {
        app.lsp_manager.poll();
        assert!(
            app.lsp_manager.startup_errors.is_empty(),
            "{:?}",
            app.lsp_manager.startup_errors
        );
        if start.elapsed() > Duration::from_secs(5) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    app.lsp_manager.hover_content.clone()
}

/// A guest that counts source and settings updates, answers hover with the
/// counts, reports one diagnostic per document and traps on a hover in a file
/// named `boom.x`.
fn write_guest(dir: &Path) {
    let quote = |s: &str| s.replace('"', r"\22");
    let caps = r#"{"capabilities":{"hoverProvider":true,"diagnosticProvider":{"interFileDependencies":true,"workspaceDiagnostics":false}}}"#;
    let hover = r#"{"contents":"u0c0"}"#;
    let diag = r#"{"kind":"full","items":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"severity":2,"message":"from guest"}]}"#;
    let u_digit = 320 + hover.find("u0").unwrap() + 1;
    let c_digit = 320 + hover.find("c0").unwrap() + 1;
    let ret = |at: usize, len: usize| {
        format!("(return (i64.or (i64.shl (i64.const {at}) (i64.const 32)) (i64.const {len})))")
    };
    let wat = format!(
        r#"(module
  (import "vtcode" "language_fuel" (func $fuel (result i64)))
  (memory (export "memory") 32)
  (global $updates (mut i32) (i32.const 0))
  (global $configs (mut i32) (i32.const 0))
  (data (i32.const 0) "initialize")
  (data (i32.const 16) "vtcode/update")
  (data (i32.const 32) "textDocument/hover")
  (data (i32.const 64) "boom")
  (data (i32.const 80) "{config}")
  (data (i32.const 96) "textDocument/diagnostic")
  (data (i32.const 128) "{caps}")
  (data (i32.const 320) "{hover}")
  (data (i32.const 384) "{diag}")
  (func (export "vtcode_activate") (result i32) (i32.const 0))
  (func (export "vtcode_language_reserve") (param i32) (result i32) (i32.const 65536))
  (func $has (param $p i32) (param $len i32) (param $n i32) (param $nlen i32) (result i32)
    (local $i i32) (local $j i32)
    (loop $outer
      (if (i32.gt_s (i32.add (local.get $i) (local.get $nlen)) (local.get $len))
        (then (return (i32.const 0))))
      (local.set $j (i32.const 0))
      (block $mismatch
        (loop $inner
          (if (i32.eq (local.get $j) (local.get $nlen)) (then (return (i32.const 1))))
          (br_if $mismatch
            (i32.ne
              (i32.load8_u (i32.add (local.get $p) (i32.add (local.get $i) (local.get $j))))
              (i32.load8_u (i32.add (local.get $n) (local.get $j)))))
          (local.set $j (i32.add (local.get $j) (i32.const 1)))
          (br $inner)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $outer))
    (i32.const 0))
  (func $digit (param $n i32) (result i32)
    (i32.add (i32.const 48) (select (local.get $n) (i32.const 9) (i32.lt_u (local.get $n) (i32.const 10)))))
  (func (export "vtcode_language_handle") (param $h i32) (result i64)
    ;; Every call has a budget.
    (if (i64.le_s (call $fuel) (i64.const 0)) (then unreachable))
    (if (call $has (i32.const 65536) (local.get $h) (i32.const 16) (i32.const 13))
      (then
        (if (call $has (i32.const 65536) (local.get $h) (i32.const 80) (i32.const {config_len}))
          (then (global.set $configs (i32.add (global.get $configs) (i32.const 1))))
          (else (global.set $updates (i32.add (global.get $updates) (i32.const 1)))))
        (return (i64.const 0))))
    (if (call $has (i32.const 65536) (local.get $h) (i32.const 32) (i32.const 18))
      (then
        (if (call $has (i32.const 65536) (local.get $h) (i32.const 64) (i32.const 4)) (then unreachable))
        (i32.store8 (i32.const {u_digit}) (call $digit (global.get $updates)))
        (i32.store8 (i32.const {c_digit}) (call $digit (global.get $configs)))
        {ret_hover}))
    (if (call $has (i32.const 65536) (local.get $h) (i32.const 96) (i32.const 23))
      (then {ret_diag}))
    (if (call $has (i32.const 65536) (local.get $h) (i32.const 0) (i32.const 10))
      (then {ret_caps}))
    (i64.const 0)))"#,
        config = quote(r#""config":true"#),
        config_len = r#""config":true"#.len(),
        caps = quote(caps),
        hover = quote(hover),
        diag = quote(diag),
        ret_hover = ret(320, hover.len()),
        ret_diag = ret(384, diag.len()),
        ret_caps = ret(128, caps.len()),
    );
    std::fs::write(dir.join("lang.wat"), wat).unwrap();
    let manifest = serde_json::json!({
        "id": "lang-test", "name": "Lang", "version": "1.0.0", "apiVersion": "3",
        "main": "lang.wat",
        "languageServer": {
            "language": "xlang", "filePatterns": ["*.x"], "workspaceFiles": true,
            "configFiles": ["build/flags.txt"]
        }
    });
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
}

fn start(root: &Path, ext: &Path) -> App {
    let (found, notices) = crate::extension_manifest::discover_extensions(&[ext.to_owned()]);
    assert_eq!(found.len(), 1, "{notices:?}");
    let mut app = App::test_new();
    app.tabs.clear();
    app.explorer.root = root.to_owned();
    let notices = app.extension_manager.sync_discovered(found, notices);
    app.refresh_language_servers(false);
    assert!(
        app.lsp_manager.wasm_servers.contains_key("xlang"),
        "{notices:?}"
    );
    app
}

#[test]
fn wasm_worker_restarts_trapped_guest_publishes_diagnostics_and_watches_settings() {
    let ext = tempfile::tempdir().unwrap();
    write_guest(ext.path());
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    std::fs::create_dir(root.join("build")).unwrap();
    // Settings may live in a build folder that the source scan skips.
    std::fs::write(root.join("build/flags.txt"), "-DONE").unwrap();
    std::fs::write(root.join("build/skipped.x"), "never indexed").unwrap();
    let a: PathBuf = root.join("a.x");
    let boom = root.join("boom.x");
    std::fs::write(&a, "alpha").unwrap();
    std::fs::write(&boom, "beta").unwrap();
    std::fs::write(root.join("c.x"), "gamma").unwrap();
    let mut app = start(root, ext.path());
    open(&mut app, &a);
    // a.x is sent open and from disk is skipped; boom.x and c.x from disk,
    // between requests. Settings come before any source.
    let started = Instant::now();
    let first = loop {
        let text = hover(&mut app, &a).expect("hover");
        assert!(text.contains("c1"), "settings file not supplied: {text}");
        let updates = text.chars().nth(1).unwrap().to_digit(10).unwrap();
        if updates >= 3 {
            break text;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "{text}");
    };
    // Pull diagnostics are published for the open document.
    wait(&mut app, "diagnostics", |a_| {
        a_.lsp_manager
            .diagnostics
            .get(&a)
            .is_some_and(|d| d.iter().any(|d| d.message == "from guest"))
    });
    // A trap answers the request with an error and rebuilds the guest from
    // the same sources. The provider keeps working.
    open(&mut app, &boom);
    assert_eq!(hover(&mut app, &boom), None);
    assert!(app.lsp_manager.startup_errors.is_empty());
    // The rebuilt guest gets the open documents at once and the workspace
    // files between requests.
    let started = Instant::now();
    loop {
        let after = hover(&mut app, &a).expect("hover after restart");
        assert!(after.contains("c1"), "{after}");
        let replayed = after.chars().nth(1).unwrap().to_digit(10).unwrap();
        if replayed >= 3 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "sources not replayed: {first} then {after}"
        );
    }
    // A changed settings file is sent again.
    std::fs::write(root.join("build/flags.txt"), "-DTWO").unwrap();
    let change = crate::background::WorkspacePathChange {
        is_dir: false,
        observed_at: Instant::now(),
        path: root.join("build/flags.txt"),
        exists: true,
        modified: None,
        len: Some(6),
    };
    assert!(app.lsp_manager.refresh_wasm_sources(&[change], false));
    let start = Instant::now();
    loop {
        let text = hover(&mut app, &a).expect("hover");
        if text.contains("c2") {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{text}");
    }
    // Repeated traps stop the provider instead of looping: two more restarts
    // are allowed, the next trap is reported.
    for _ in 0..2 {
        assert_eq!(hover(&mut app, &boom), None);
    }
    assert!(app.lsp_manager.request_hover(&boom, 0, 0));
    wait(&mut app, "the provider to stop", |a| {
        !a.lsp_manager.startup_errors.is_empty()
    });
}

#[test]
fn an_on_demand_index_loads_an_open_file_and_what_it_includes() {
    let ext = tempfile::tempdir().unwrap();
    write_guest(ext.path());
    let manifest = ext.path().join("extension.json");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    value["languageServer"]["sourceScope"] = serde_json::json!({"onDemand": true});
    std::fs::write(&manifest, value.to_string()).unwrap();
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    let main = write("p/main.x", "#include \"a.x\"\n");
    write("p/a.x", "#include \"b.x\"\n");
    let b = write("p/b.x", "b\n");
    write("p/build/flags.txt", "flags\n");
    for i in 0..20 {
        write(&format!("p/unrelated{i}.x"), "x\n");
        write(&format!("q{i}/other.x"), "x\n");
    }
    let mut app = start(&root, ext.path());
    open(&mut app, &main);
    // main.x, a.x and b.x of 43 files.
    wait(&mut app, "the include chain", |a| {
        let scope = a.lsp_manager.wasm_scopes.get("xlang");
        scope.is_some_and(|s| s.count == 3)
    });
    let scope = app.lsp_manager.wasm_scopes["xlang"].clone();
    assert!(scope.active.path().ends_with("p"));
    let shown = hover(&mut app, &main).unwrap();
    assert_eq!(shown.trim(), "u3c1");
    // An included file changes on disk: only it is read again.
    std::fs::write(&b, "changed\n").unwrap();
    app.lsp_manager.refresh_wasm_sources(&[], true);
    let start = Instant::now();
    loop {
        app.lsp_manager.hover_content = None;
        if hover(&mut app, &main).is_some_and(|h| h.trim() == "u4c1") {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(20));
    }
}

/// Fuel and time of the C/C++ Navigator on a real project, request by request,
/// through the same guest calls as the worker. Run with
/// `VTCODE_CPP_DIR=<extension> VTCODE_CPP_PROJECT=<sources>`.
#[test]
#[ignore = "requires VTCODE_CPP_DIR and VTCODE_CPP_PROJECT"]
fn cpp_wasm_fuel_on_real_project() {
    use serde_json::json;
    let dir = PathBuf::from(std::env::var_os("VTCODE_CPP_DIR").unwrap());
    let project = PathBuf::from(std::env::var_os("VTCODE_CPP_PROJECT").unwrap());
    let engine = crate::extensions::new_extension_engine();
    let module = wasmtime::Module::from_file(&engine, dir.join("cpp.wasm")).unwrap();
    let mut guest = super::Guest::new(&module, None).unwrap();
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}});
    let caps = guest
        .call(&serde_json::to_vec(&init).unwrap(), &[])
        .unwrap();
    assert!(caps["capabilities"]["diagnosticProvider"].is_object());
    let patterns: Vec<String> = [
        "c", "cc", "cpp", "cxx", "h", "hh", "hpp", "hxx", "inl", "ipp",
    ]
    .iter()
    .map(|e| format!("*.{e}"))
    .collect();
    let stopped = crate::background::CancellationToken::new();
    let scan = super::projects::scan_folder(&project, &project, &patterns, &stopped).unwrap();
    let mut total = 0usize;
    let mut worst_update = (0u64, String::new());
    let mut slowest = (Duration::ZERO, 0usize, String::new());
    let start = Instant::now();
    let mut files = Vec::new();
    for path in &scan.paths {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        if total + text.len() > super::MAX_INDEX || text.len() > super::MAX_SOURCE {
            continue;
        }
        total += text.len();
        let uri = url::Url::from_file_path(path).unwrap().to_string();
        let t = Instant::now();
        guest.update(&uri, None, None, &text).unwrap();
        if t.elapsed() > slowest.0 {
            slowest = (t.elapsed(), text.len(), path.display().to_string());
        }
        if guest.last_fuel > worst_update.0 {
            worst_update = (guest.last_fuel, path.display().to_string());
        }
        files.push((path.clone(), uri, text));
    }
    println!(
        "indexed {} files, {:.1} MiB in {:.2?}; worst update {:.0} M fuel {}",
        files.len(),
        total as f64 / (1 << 20) as f64,
        start.elapsed(),
        worst_update.0 as f64 / 1e6,
        worst_update.1
    );
    println!(
        "slowest update {:.2?} for {} KiB {}",
        slowest.0,
        slowest.1 >> 10,
        slowest.2
    );
    // The largest sources first, then headers for header-only projects.
    files.sort_by_key(|f| {
        (
            f.0.extension().is_some_and(|e| e == "h"),
            std::cmp::Reverse(f.2.len()),
        )
    });
    let mut stats: std::collections::BTreeMap<String, (usize, u64, Duration, String)> =
        Default::default();
    for (path, uri, text) in files.iter().take(4) {
        guest.update(uri, Some(1), None, text).unwrap();
        guest.pending_parse_bytes = text.len();
        let mut positions = Vec::new();
        for (line, s) in text.lines().enumerate() {
            if let Some(col) = s.find(|c: char| c.is_ascii_alphabetic()) {
                positions.push((line, s[..col].encode_utf16().count()));
            }
        }
        let step = (positions.len() / 40).max(1);
        let doc_methods = [
            "textDocument/diagnostic",
            "textDocument/semanticTokens/full",
            "textDocument/documentSymbol",
            "vtcode/sidebar",
        ];
        let pos_methods = [
            "textDocument/hover",
            "textDocument/completion",
            "textDocument/definition",
            "textDocument/references",
            "vtcode/inspect",
            "textDocument/prepareCallHierarchy",
        ];
        let mut requests = Vec::new();
        for m in doc_methods {
            requests.push((m, json!({"textDocument":{"uri":uri},"view":"outline"})));
        }
        for &(l, c) in positions.iter().step_by(step) {
            for m in pos_methods {
                let view = if m == "vtcode/inspect" {
                    ["uses", "calls", "class"][l % 3]
                } else {
                    ""
                };
                requests.push((m, json!({"textDocument":{"uri":uri},"position":{"line":l,"character":c},"view":view,"context":{"includeDeclaration":true}})));
            }
        }
        for (method, params) in requests {
            let message = json!({"jsonrpc":"2.0","id":2,"method":method,"params":params});
            let t = Instant::now();
            let result = guest.call_with(
                &serde_json::to_vec(&message).unwrap(),
                &[],
                super::document_fuel(method, text.len()),
            );
            let elapsed = t.elapsed();
            guest.pending_parse_bytes = 0;
            let key = match params["view"].as_str() {
                Some(v) if !v.is_empty() => format!("{method}:{v}"),
                _ => method.to_string(),
            };
            let at = format!(
                "{}:{}",
                path.file_name().unwrap().to_string_lossy(),
                params["position"]["line"].as_u64().map_or(0, |l| l + 1)
            );
            if let Err(error) = result {
                panic!("{key} at {at} trapped after {elapsed:.2?}: {error:#}");
            }
            let entry = stats
                .entry(key)
                .or_insert((0, 0, Duration::ZERO, String::new()));
            entry.0 += 1;
            if guest.last_fuel > entry.1 {
                entry.1 = guest.last_fuel;
                entry.3 = at;
            }
            entry.2 = entry.2.max(elapsed);
        }
    }
    println!(
        "{:<40} {:>6} {:>12} {:>10}  where",
        "method", "calls", "max M fuel", "max time"
    );
    for (key, (calls, fuel, time, at)) in stats {
        let budget = super::request_fuel(key.split(':').next().unwrap()) as f64 / 1e6;
        println!(
            "{key:<40} {calls:>6} {:>12.0} {time:>10.2?}  {at}  (base {budget:.0} M)",
            fuel as f64 / 1e6
        );
    }
}

/// How soon an opened file of a large workspace is answered, through the real
/// worker: its own requests come before the rest of the workspace is read,
/// requests made every 100 ms while it is read are not held up by a large
/// file, its diagnostics come before the rest, and a workspace-wide request
/// waits for all of it. Run with
/// `VTCODE_CPP_DIR=<extension> VTCODE_CPP_PROJECT=<folder> VTCODE_CPP_FILE=<file in it>`,
/// and `VTCODE_CPP_BUSY_MS` for how long requests keep coming (3000),
/// `VTCODE_CPP_WORD` for a name in it to find references of, and
/// `VTCODE_CPP_REMOTE=1` to go through a remote service. With
/// `VTCODE_HEADLESS_SSH_ARGS=<JSON argument list>` that service is started by
/// this command, over real SSH, in a copy of the project.
#[test]
#[ignore = "requires VTCODE_CPP_DIR, VTCODE_CPP_PROJECT and VTCODE_CPP_FILE"]
fn cpp_wasm_open_file_first() {
    let dir = PathBuf::from(std::env::var_os("VTCODE_CPP_DIR").unwrap());
    let root = PathBuf::from(std::env::var_os("VTCODE_CPP_PROJECT").unwrap());
    let file = PathBuf::from(std::env::var_os("VTCODE_CPP_FILE").unwrap());
    let (found, notices) = crate::extension_manifest::discover_extensions(&[dir]);
    assert_eq!(found.len(), 1, "{notices:?}");
    let mut app = App::test_new();
    app.tabs.clear();
    let mut file = file;
    let on_disk = file.clone();
    // Through the protocol of a remote workspace, on this computer.
    if std::env::var_os("VTCODE_CPP_REMOTE").is_some() {
        let workspace = if let Some(args) = std::env::var_os("VTCODE_HEADLESS_SSH_ARGS") {
            let args: Vec<String> = serde_json::from_slice(&std::fs::read(args).unwrap()).unwrap();
            crate::remote::tests::raw_launch(args.into_iter().map(Into::into))
                .start(ratatui::layout::Size::new(120, 40), Default::default())
                .unwrap()
                .workspace_for_test()
                .unwrap()
        } else {
            crate::remote::workspace::Workspace::new(crate::remote::tests::connection(
                &root,
                Default::default(),
                Default::default(),
            ))
        };
        let name = file.strip_prefix(&root).unwrap().to_string_lossy();
        file = workspace.target_key(&name.replace('\\', "/")).unwrap();
        app.explorer.root = workspace.view_root.clone();
        app.remote_workspace = Some(workspace);
    } else {
        app.explorer.root = root.clone();
    }
    let notices = app.extension_manager.sync_discovered(found, notices);
    app.refresh_language_servers(false);
    assert!(
        app.lsp_manager.wasm_servers.contains_key("cpp"),
        "{notices:?}"
    );
    // The first identifier of the first line that is code.
    let text = std::fs::read_to_string(&on_disk).unwrap();
    let word = std::env::var("VTCODE_CPP_WORD").ok();
    let (line, col) = text
        .lines()
        .enumerate()
        .find_map(|(i, l)| {
            let t = l.trim_start();
            if t.is_empty() || t.starts_with(['#', '/', '*']) {
                return None;
            }
            if let Some(word) = &word {
                return Some((i as u32, l.find(word)? as u32));
            }
            let col = l.find(|c: char| c.is_ascii_alphabetic() || c == '_')?;
            Some((i as u32, col as u32))
        })
        .unwrap();
    let opened = Instant::now();
    open_text(&mut app, &file, &text);
    let start = Instant::now();
    while !app.lsp_manager.request_hover(&file, line, col) {
        app.lsp_manager.poll();
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "hover never sent"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    wait(&mut app, "hover", |a| {
        a.lsp_manager.active_hover_id.is_none()
    });
    let hovered = opened.elapsed();
    // Busy input: large background files must wait.
    let mut slowest = Duration::ZERO;
    let mut diagnosed = None;
    let busy = Instant::now();
    let busy_for = std::env::var("VTCODE_CPP_BUSY_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(Duration::from_secs(3), Duration::from_millis);
    while busy.elapsed() < busy_for {
        let sent = Instant::now();
        while !app.lsp_manager.request_hover(&file, line, col) {
            app.lsp_manager.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        wait(&mut app, "hover", |a| {
            a.lsp_manager.active_hover_id.is_none()
        });
        slowest = slowest.max(sent.elapsed());
        while sent.elapsed() < Duration::from_millis(100) {
            app.lsp_manager.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    // A pause lets the diagnostics through.
    let messages = |a: &App| -> Vec<String> {
        let found = a.lsp_manager.diagnostics.get(&file).into_iter().flatten();
        found
            .map(|d| format!("{}: {}", d.line + 1, d.message))
            .collect()
    };
    let mut early = Vec::new();
    let paused = Instant::now();
    while paused.elapsed() < Duration::from_secs(2) {
        app.lsp_manager.poll();
        if diagnosed.is_none() && app.lsp_manager.diagnostics.contains_key(&file) {
            diagnosed = Some(opened.elapsed());
            early = messages(&app);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let start = Instant::now();
    assert!(app.lsp_manager.request_references(&file, line, col));
    while !app.lsp_manager.references_dirty {
        app.lsp_manager.poll();
        assert!(
            start.elapsed() < Duration::from_secs(300),
            "references never answered"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let referenced = start.elapsed();
    let start = Instant::now();
    app.lsp_manager.references_dirty = false;
    app.lsp_manager.refresh_wasm_sources(&[], true);
    assert!(app.lsp_manager.request_references(&file, line, col));
    wait(&mut app, "references", |a| a.lsp_manager.references_dirty);
    println!(
        "references again after a change on disk took {:.2?}",
        start.elapsed()
    );
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_secs(2) {
        app.lsp_manager.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    println!(
        "slowest hover while busy {slowest:.2?}; diagnostics after {diagnosed:.2?}: {early:?} first, {:?} once all is read",
        messages(&app)
    );
    println!(
        "{}:{}:{}: hover after {hovered:.2?}, references took {referenced:.2?}, {} references",
        file.display(),
        line + 1,
        col + 1,
        app.lsp_manager.reference_locations.len()
    );
}

/// Two applications that share a library in a workspace of many projects:
/// answers must reach across files the index never held, locally and over a
/// remote connection. `VTCODE_CPP_DIR=<extension>`.
#[test]
#[ignore = "requires VTCODE_CPP_DIR"]
fn cpp_wasm_navigates_on_demand() {
    let dir = PathBuf::from(std::env::var_os("VTCODE_CPP_DIR").unwrap());
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().to_owned();
    let main = "#include \"app.h\"\n#include \"log.h\"\n#include \"nowhere.h\"\nint main(void)\n{\n    log_it(1);\n    return app_run();\n}\n";
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
    };
    write("app/Makefile", "CFLAGS = -Iinclude -I../lib/include\n");
    write("app/src/main.c", main);
    write("app/include/app.h", "int app_run(void);\n");
    write(
        "app/src/run.c",
        "#include \"app.h\"\n#include \"log.h\"\nint app_run(void)\n{\n    return log_it(2);\n}\n",
    );
    write("lib/Makefile", "all:\n");
    write("lib/include/log.h", "int log_it(int level);\n");
    write(
        "lib/src/log.c",
        "#include \"log.h\"\nint log_it(int level)\n{\n    return level;\n}\n",
    );
    write("gui/Makefile", "CFLAGS = -I../lib/include\n");
    write(
        "gui/src/gui.c",
        "#include \"log.h\"\nint gui(void) { return log_it(3); }\n",
    );
    for i in 0..40 {
        write(&format!("p{i}/Makefile"), "all:\n");
        write(
            &format!("p{i}/src/x.c"),
            "int log_it(int a) { return a; }\nint app_run(void) { return log_it(1); }\n",
        );
    }
    for remote in [false, true] {
        let (found, notices) =
            crate::extension_manifest::discover_extensions(std::slice::from_ref(&dir));
        assert_eq!(found.len(), 1, "{notices:?}");
        let mut app = App::test_new();
        app.tabs.clear();
        let traffic = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let key: Box<dyn Fn(&str) -> PathBuf> = if remote {
            let workspace = crate::remote::workspace::Workspace::new(
                crate::remote::tests::connection_with_traffic(
                    &root,
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    traffic.clone(),
                ),
            );
            app.explorer.root = workspace.view_root.clone();
            app.remote_workspace = Some(workspace.clone());
            app.lsp_manager.remote_workspace = Some(workspace.clone());
            Box::new(move |name| workspace.target_key(name).unwrap())
        } else {
            app.explorer.root = root.clone();
            let root = root.clone();
            Box::new(move |name| name.split('/').fold(root.clone(), |p, n| p.join(n)))
        };
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_language_servers(false);
        assert!(
            app.lsp_manager.wasm_servers.contains_key("cpp"),
            "{notices:?}"
        );
        let started = Instant::now();
        let file = key("app/src/main.c");
        open_text(&mut app, &file, main);
        // The chain: main.c, app.h, log.h; main.c has no header of its own.
        wait(&mut app, "the include chain", |a| {
            let scope = a.lsp_manager.wasm_scopes.get("cpp");
            scope.is_some_and(|s| s.count == 3)
        });
        assert_eq!(app.lsp_manager.wasm_scopes["cpp"].active.path(), key("app"));
        println!(
            "remote {remote}: chain after {:.2?}, {} bytes received",
            started.elapsed(),
            traffic.load(std::sync::atomic::Ordering::Relaxed)
        );
        wait(&mut app, "diagnostics", |a| {
            a.lsp_manager.diagnostics.contains_key(&file)
        });
        let messages: Vec<_> = app.lsp_manager.diagnostics[&file]
            .iter()
            .map(|d| d.line)
            .collect();
        assert_eq!(messages, [2], "only nowhere.h is missing");
        let place = |uri: &lsp_types::Url| uri.to_file_path().unwrap();
        let define = |app: &mut App, line, col| {
            let started = Instant::now();
            assert!(app.lsp_manager.request_definition(&file, line, col));
            app.lsp_manager.definition_dirty = false;
            wait(app, "definition", |a| a.lsp_manager.definition_dirty);
            println!("  definition in {:.2?}", started.elapsed());
            let found = &app.lsp_manager.definition_locations;
            found
                .iter()
                .map(|l| (place(&l.uri), l.range.start.line))
                .collect::<Vec<_>>()
        };
        assert_eq!(define(&mut app, 6, 12), [(key("app/src/run.c"), 2)]);
        assert_eq!(define(&mut app, 5, 5), [(key("lib/src/log.c"), 1)]);
        let started = Instant::now();
        assert!(app.lsp_manager.request_references(&file, 5, 5));
        wait(&mut app, "references", |a| a.lsp_manager.references_dirty);
        println!("  references in {:.2?}", started.elapsed());
        let mut uses: Vec<_> = app
            .lsp_manager
            .reference_locations
            .iter()
            .map(|l| place(&l.uri))
            .collect();
        uses.sort();
        let mut expected = [
            "app/src/main.c",
            "app/src/run.c",
            "gui/src/gui.c",
            "lib/include/log.h",
            "lib/src/log.c",
        ]
        .map(&key);
        expected.sort();
        assert_eq!(uses, expected);
        assert!(app.lsp_manager.request_rename(&file, 5, 5, "log_all"));
        wait(&mut app, "rename", |a| a.lsp_manager.rename_edit.is_some());
        let edit = app.lsp_manager.rename_edit.take().unwrap();
        assert_eq!(edit.changes.unwrap().len(), 5);
        // main.c, its headers, and the files with those two names.
        assert_eq!(app.lsp_manager.wasm_scopes["cpp"].count, 6);
    }
}
