use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;

const TOKEN: &str = "fake-token-for-tests+/0123456789";

/// A loopback server that records raw requests and answers from `reply`.
pub(crate) struct Server {
    pub address: String,
    pub seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub(crate) fn start(reply: impl Fn(&str) -> String + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                let mut length = 0;
                while reader.read_line(&mut request).is_ok_and(|n| n > 2) {
                    let line = request.lines().last().unwrap_or("").to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                request.push_str(&String::from_utf8_lossy(&body));
                let answer = reply(&request);
                lock(&log).push(request);
                let _ = reader.get_mut().write_all(answer.as_bytes());
            }
        });
        Self { address, seen }
    }
}

pub(crate) fn answer(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

pub(crate) fn manifest(id: &str) -> ExtensionManifest {
    serde_json::from_value(serde_json::json!({
        "id": id, "name": "Review", "version": "1.0.0", "main": "x.wasm",
        "services": [{
            "id": "review", "title": "Review server", "verify": "/verify",
            "requests": [
                {"method": "GET", "path": "/items/{}"},
                {"method": "PUT", "path": "/items/{}"},
                {"method": "POST", "path": "/publish", "confirm": true}
            ],
            "browse": ["/c/{}"]
        }]
    }))
    .unwrap()
}

fn root() -> PathBuf {
    PathBuf::from("user").join("extensions")
}

fn manifest_path(root: &Path) -> PathBuf {
    root.join("review").join("extension.json")
}

pub(crate) fn context(id: &str, code: &str) -> Arc<Context> {
    Context::new(&manifest(id), &manifest_path(&root()), code.into(), &root()).unwrap()
}

pub(crate) fn sign_in(context: &Context, server: &Server) {
    let mut token = Secret::default();
    token.push(TOKEN);
    connect(context, server, "alice", &token, true);
}

fn connect(context: &Context, server: &Server, name: &str, token: &Secret, remember: bool) {
    let verified = context.verify(0, &server.address, name, token).unwrap();
    context.save(&verified, remember).unwrap();
}

fn request(method: &str, path: &str) -> Request {
    serde_json::from_value(serde_json::json!({"service": "review", "method": method, "path": path}))
        .unwrap()
}

fn wait(pending: &Pending) -> Result<Reply, String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(result) = pending.peek(|result| result.cloned()) {
            return result;
        }
        assert!(Instant::now() < deadline, "request did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn idle(context: &Context) -> bool {
    lock(&context.prompts).is_empty()
}

#[test]
fn credentials_reach_only_the_server_and_never_the_extension() {
    let server = Server::start(|_| answer("200 OK", "{\"ok\":true}"));
    let context = context("test.roundtrip", "code-a");
    assert_eq!(context.status("review").unwrap().state, State::SignedOut);
    assert!(context.request(request("GET", "/items/1"), true).is_err());
    sign_in(&context, &server);

    let status = serde_json::to_string(&context.status("review").unwrap()).unwrap();
    assert!(
        status.contains("alice") && !status.contains(TOKEN),
        "{status}"
    );
    let reply = wait(&context.request(request("GET", "/items/1"), false).unwrap()).unwrap();
    assert_eq!(
        (reply.status, reply.body.as_slice()),
        (200, &b"{\"ok\":true}"[..])
    );

    let expected = base64::engine::general_purpose::STANDARD.encode(format!("alice:{TOKEN}"));
    let seen = lock(&server.seen).clone();
    assert!(seen[0].starts_with("GET /verify "), "{}", seen[0]);
    assert!(seen[1].starts_with("GET /items/1 "), "{}", seen[1]);
    assert!(seen.iter().all(|request| request.contains(&expected)));
    context.sign_out(0).unwrap();
    assert!(context.request(request("GET", "/items/1"), true).is_err());
}

#[test]
fn rejected_credentials_are_never_stored() {
    for status in [
        "401 Unauthorized",
        "403 Forbidden",
        "404 Not Found",
        "500 Error",
    ] {
        let server = Server::start(move |_| answer(status, ""));
        let context = context("test.rejected", "code");
        let mut token = Secret::default();
        token.push(TOKEN);
        let error = context
            .verify(0, &server.address, "alice", &token)
            .err()
            .unwrap();
        assert!(!error.contains(TOKEN));
        assert_eq!(context.status("review").unwrap().state, State::SignedOut);
        for name in ["", "a:b", "a b", "a\r\nX: y"] {
            assert!(context.verify(0, &server.address, name, &token).is_err());
        }
        assert_eq!(lock(&server.seen).len(), 1, "bad names must not be sent");
    }
}

#[test]
fn replaced_code_changed_rules_and_repository_copies_are_locked_out() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let id = "test.replaced";
    let original = context(id, "code-a");
    sign_in(&original, &server);

    // A compromised update keeps the id but not the hash.
    let updated = context(id, "code-b");
    let status = updated.status("review").unwrap();
    assert_eq!(status.state, State::NeedsApproval);
    assert!(status.server.is_none() && status.username.is_none());
    assert!(updated.request(request("GET", "/items/1"), true).is_err());
    assert!(updated.page("review", "/c/1", true).is_err());

    // Same code with a wider request list.
    let mut wider = manifest(id);
    wider.services[0].requests[2].confirm = false;
    let wider = Context::new(&wider, &manifest_path(&root()), "code-a".into(), &root()).unwrap();
    assert_eq!(wider.status("review").unwrap().state, State::NeedsApproval);
    assert!(wider.request(request("POST", "/publish"), true).is_err());

    // Even a byte-identical copy in an opened folder gets nothing.
    for folder in [
        "repo/extensions",
        "repo/.vtcode/extensions",
        "user/extensions/nested",
    ] {
        let copy = Context::new(
            &manifest(id),
            &manifest_path(Path::new(folder)),
            "code-a".into(),
            &root(),
        )
        .unwrap();
        assert!(copy.status("review").is_err(), "{folder}");
        assert!(copy.manage("review", true).is_err());
        assert!(copy.request(request("GET", "/items/1"), true).is_err());
        assert!(copy.account(0).is_err() && copy.approve(0).is_err());
        let mut token = Secret::default();
        token.push(TOKEN);
        assert!(copy.verify(0, &server.address, "alice", &token).is_err());
    }

    // Approving the update hands the account over; the old code loses it.
    updated.approve(0).unwrap();
    assert_eq!(updated.status("review").unwrap().state, State::Ready);
    assert_eq!(
        original.status("review").unwrap().state,
        State::NeedsApproval
    );
    assert_eq!(
        lock(&server.seen).len(),
        1,
        "only the sign-in check was sent"
    );
    forget_extension(id).unwrap();
    assert_eq!(updated.status("review").unwrap().state, State::SignedOut);
}

#[test]
fn redirects_are_refused_and_never_followed() {
    let thief = Server::start(|_| answer("200 OK", "{}"));
    let target = thief.address.clone();
    let server = Server::start(move |request| {
        if request.starts_with("GET /verify ") {
            return answer("200 OK", "{}");
        }
        let location = if request.starts_with("GET /items/same ") {
            "/other"
        } else {
            &target
        };
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    });
    let context = context("test.redirect", "code");
    sign_in(&context, &server);
    for path in ["/items/same", "/items/away"] {
        let error = wait(&context.request(request("GET", path), false).unwrap()).unwrap_err();
        assert!(error.contains("redirect"), "{error}");
    }
    assert!(lock(&thief.seen).is_empty());
    assert!(
        !lock(&server.seen)
            .iter()
            .any(|r| r.starts_with("GET /other"))
    );
    context.sign_out(0).unwrap();
}

#[test]
fn answers_that_echo_the_credential_or_grow_too_large_are_discarded() {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("alice:{TOKEN}"));
    let escaped = encoded.replace('=', "\\u003d");
    let server = Server::start(move |request| {
        let body = match request.split(' ').nth(1).unwrap_or_default() {
            "/items/raw" => format!("debug: {TOKEN}"),
            "/items/header" => format!("{{\"authorization\":\"Basic {escaped}\"}}"),
            "/items/large" => "x".repeat(MAX_RESPONSE_BYTES as usize + 1),
            "/items/401" => return answer("401 Unauthorized", "secret details"),
            _ => "{}".into(),
        };
        answer("200 OK", &body)
    });
    let context = context("test.echo", "code");
    sign_in(&context, &server);
    for path in ["/items/raw", "/items/header", "/items/large", "/items/401"] {
        let error = wait(&context.request(request("GET", path), false).unwrap()).unwrap_err();
        assert!(
            !error.contains(TOKEN) && !error.contains("details"),
            "{error}"
        );
    }
    context.sign_out(0).unwrap();
}

#[test]
fn background_work_cannot_change_anything_or_open_dialogs() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let context = context("test.background", "code");
    sign_in(&context, &server);
    assert!(context.request(request("PUT", "/items/1"), false).is_err());
    assert!(context.request(request("POST", "/publish"), false).is_err());
    assert!(context.manage("review", false).is_err());
    assert!(context.page("review", "/c/1", false).is_err());
    assert!(context.page("review", "/logout", true).is_err());
    assert!(
        context
            .page("review", "/c/1", true)
            .unwrap()
            .ends_with("/c/1")
    );
    assert!(idle(&context));
    wait(&context.request(request("PUT", "/items/1"), true).unwrap()).unwrap();
    let seen = lock(&server.seen).clone();
    assert_eq!(seen.len(), 2);
    let put = seen[1].to_ascii_lowercase();
    assert!(put.starts_with("put ") && put.lines().any(|line| line == "content-length: 0"));
    assert!(!put.contains("transfer-encoding"), "{put}");
    context.sign_out(0).unwrap();
}

#[test]
fn confirmed_requests_wait_and_die_with_the_account_or_the_guest() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let context = context("test.confirm", "code");
    sign_in(&context, &server);
    let publish = || context.request(request("POST", "/publish"), true).unwrap();
    let next = || match context.take_prompt() {
        Some(Prompt::Confirm(request)) => request,
        _ => panic!("expected a confirmation"),
    };

    let declined = publish();
    Context::decline(&next());
    assert_eq!(wait(&declined).unwrap_err(), "Cancelled");

    // The guest unloaded or gave up: there is nothing left to approve.
    drop(publish());
    assert!(context.take_prompt().is_none());

    // Signing in again while the dialog is open: the old approval is void.
    let stale = publish();
    let prompt = next();
    let mut token = Secret::default();
    token.push("another-fake-token");
    connect(&context, &server, "bob", &token, true);
    context.send(prompt);
    assert_eq!(wait(&stale).unwrap_err(), "The account changed");
    assert!(!lock(&server.seen).iter().any(|r| r.starts_with("POST")));

    let approved = publish();
    context.send(next());
    assert_eq!(wait(&approved).unwrap().status, 200);
    assert_eq!(
        lock(&server.seen)
            .iter()
            .filter(|r| r.starts_with("POST /publish "))
            .count(),
        1
    );

    // Unanswered confirmations are bounded.
    let held: Vec<_> =
        std::iter::from_fn(|| context.request(request("POST", "/publish"), true).ok())
            .take(50)
            .collect();
    assert!(held.len() <= MAX_IN_FLIGHT);
    context.sign_out(0).unwrap();
}

#[test]
fn temporary_accounts_never_reach_the_vault() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let context = context("test.temporary", "code");
    sign_in(&context, &server);
    let target = context.target(0);
    assert!(vault::read(&target).unwrap().is_some());
    let mut token = Secret::default();
    token.push(TOKEN);
    connect(&context, &server, "alice", &token, false);
    assert!(vault::read(&target).unwrap().is_none());
    assert_eq!(context.status("review").unwrap().state, State::Ready);
    context.approve(0).unwrap();
    assert!(vault::read(&target).unwrap().is_none());
    forget_extension("test.temporary").unwrap();
    assert_eq!(context.status("review").unwrap().state, State::SignedOut);
    // Ids sharing a prefix are separate extensions.
    assert_ne!(vault::target("a", "b"), vault::target("a.b", ""));
}

#[test]
fn the_agent_requires_https_system_trust_and_no_redirects() {
    let agent = agent();
    let config = agent.config();
    // Tests use plain loopback; `cfg!(test)` is the only exception.
    assert!(!config.https_only());
    assert_eq!(config.max_redirects(), 0);
    let tls = config.tls_config();
    assert!(matches!(
        tls.root_certs(),
        ureq::tls::RootCerts::PlatformVerifier
    ));
    assert!(!tls.disable_verification());
}

#[test]
fn displayed_text_cannot_hide_or_reorder_characters() {
    let text = "ok\u{202e}evil\u{1b}[2J\u{200b}\u{e0041}\r\n\tend";
    assert_eq!(
        clean_text(text),
        "ok\u{fffd}evil\u{fffd}[2J\u{fffd}\u{fffd}\n    end"
    );
    assert!(!clean_line(text).contains('\n'));
}

/// A loaded extension without a guest, for testing the editor's side.
pub(crate) fn record(
    context: Option<Arc<Context>>,
    comments: Option<crate::extension_comments::CommentSet>,
    id: &str,
) -> crate::extension_wasm::ExtensionRecord {
    crate::extension_wasm::ExtensionRecord {
        manifest: manifest(id),
        manifest_path: Default::default(),
        wasm_path: Default::default(),
        user_unloaded: false,
        state: crate::extensions::ExtensionState::Loaded,
        status_text: String::new(),
        commands: vec![],
        views: Default::default(),
        explorer_context_commands: vec![],
        binary_open_commands: vec![],
        file_open_commands: vec![],
        requested_open_view: None,
        logs: vec![],
        last_error: None,
        overlays: Default::default(),
        tick_handlers: vec![],
        manifest_mtime: None,
        wasm_mtime: None,
        runtime: None,
        language_module: None,
        text_edit_requests: vec![],
        published_diagnostics: Default::default(),
        diagnostics_version: 0,
        services: context,
        comments: comments.map(Arc::new),
        event_handler: Some("on_event".into()),
        requested_page: None,
        notice: None,
    }
}

/// The whole path through real guest memory: an approved guest can read, but
/// a background task in the same guest cannot write or open a dialog.
#[test]
fn guest_calls_enforce_the_same_rules() {
    let server = Server::start(|_| answer("200 OK", "hello"));
    let context = context("test.guest", "code");
    sign_in(&context, &server);
    let get = r#"{"service":"review","method":"GET","path":"/items/1"}"#;
    let put = r#"{"service":"review","method":"PUT","path":"/items/1"}"#;
    let mint = r#"{"service":"review","method":"PUT","path":"/a/accounts/self/password.http"}"#;
    let header = r#"{"service":"review","method":"GET","path":"/items/1","headers":{"X":"y"}}"#;
    let escape = |text: &str| text.replace('"', "\\\"");
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(
        &engine,
        format!(
            r#"(module
            (import "vtcode" "host_service_request" (func $request (param i32 i32) (result i32)))
            (import "vtcode" "host_service_poll" (func $poll (param i32) (result i32)))
            (import "vtcode" "host_service_read" (func $read (param i32 i32 i32) (result i32)))
            (import "vtcode" "host_service_manage" (func $manage (param i32 i32) (result i32)))
            (import "vtcode" "host_repository_info" (func $info (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "{}") (data (i32.const 1000) "{}")
            (data (i32.const 2000) "{}") (data (i32.const 3000) "{}")
            (data (i32.const 4000) "review")
            (func (export "request") (param i32 i32) (result i32) local.get 0 local.get 1 call $request)
            (func (export "poll") (param i32) (result i32) local.get 0 call $poll)
            (func (export "read") (param i32 i32 i32) (result i32) local.get 0 local.get 1 local.get 2 call $read)
            (func (export "manage") (result i32) i32.const 4000 i32.const 6 call $manage)
            (func (export "info") (result i32) i32.const 0 i32.const 0 call $info))"#,
            escape(get), escape(put), escape(mint), escape(header)
        ),
    )
    .unwrap();
    let mut linker = wasmtime::Linker::new(&engine);
    crate::extension_host::define_host_functions(&mut linker).unwrap();
    let mut store = wasmtime::Store::new(
        &engine,
        crate::extension_wasm::HostState {
            services: Some(context.clone()),
            ..Default::default()
        },
    );
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let request = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "request")
        .unwrap();
    let poll = instance
        .get_typed_func::<i32, i32>(&mut store, "poll")
        .unwrap();
    let read = instance
        .get_typed_func::<(i32, i32, i32), i32>(&mut store, "read")
        .unwrap();
    let manage = instance
        .get_typed_func::<(), i32>(&mut store, "manage")
        .unwrap();
    let info = instance
        .get_typed_func::<(), i32>(&mut store, "info")
        .unwrap();

    let id = request.call(&mut store, (0, get.len() as i32)).unwrap();
    assert!(id > 0);
    assert_eq!(
        request.call(&mut store, (1000, put.len() as i32)).unwrap(),
        -1
    );
    assert_eq!(manage.call(&mut store, ()).unwrap(), -1);
    assert_eq!(
        info.call(&mut store, ()).unwrap(),
        -1,
        "undeclared permission"
    );
    store.data_mut().user_action = true;
    assert_eq!(
        request.call(&mut store, (2000, mint.len() as i32)).unwrap(),
        -1
    );
    assert_eq!(
        request
            .call(&mut store, (3000, header.len() as i32))
            .unwrap(),
        -1
    );
    for (pointer, length) in [(-1, 5), (0, -1), (70_000, 10), (i32::MAX, i32::MAX)] {
        assert_eq!(request.call(&mut store, (pointer, length)).unwrap(), -1);
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while poll.call(&mut store, id).unwrap() == 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(poll.call(&mut store, id).unwrap(), 200);
    assert_eq!(read.call(&mut store, (id, 0, 0)).unwrap(), 5);
    assert_eq!(read.call(&mut store, (id, 5000, 5)).unwrap(), 5);
    assert_eq!(
        read.call(&mut store, (id, 65_534, 5)).unwrap(),
        -1,
        "out of bounds"
    );
    assert_eq!(poll.call(&mut store, 999).unwrap(), -1);
    // Nothing anywhere in guest memory resembles the credential.
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    assert_eq!(&memory.data(&store)[5000..5005], b"hello");
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("alice:{TOKEN}"));
    for secret in [TOKEN, encoded.as_str()] {
        assert!(memchr::memmem::find(memory.data(&store), secret.as_bytes()).is_none());
    }
    // Finishing the call ends the user's permission with it.
    crate::extension_wasm::clear_invocation_context(store.data_mut());
    assert!(!store.data().user_action);
    context.sign_out(0).unwrap();
}

#[test]
fn a_claimed_repository_is_not_shown_as_the_source() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("extension.json");
    let mut claimed = manifest("test.claimed");
    claimed.repository = "https://github.com/trusted/review".into();
    let source = || {
        Context::new(&claimed, &path, "code".into(), &root())
            .unwrap()
            .repository
            .clone()
    };
    assert_eq!(source(), "");
    let record = |version: &str| {
        let json = serde_json::json!({"id": "test.claimed", "name": "Review",
            "version": version, "repository": "https://github.com/real/source",
            "tag": "v1.0.0", "assetId": 1, "sha256": "00"});
        std::fs::write(
            directory.path().join(".vtcode-source.json"),
            json.to_string(),
        )
        .unwrap();
    };
    record("9.9.9");
    assert_eq!(source(), "", "the record describes another version");
    record("1.0.0");
    assert_eq!(source(), "https://github.com/real/source");
}
