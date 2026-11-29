use super::*;

fn set(json: serde_json::Value, root: &Path) -> Result<CommentSet, String> {
    CommentSet::parse(&json.to_string(), Some(root))
}

fn published(revision: &str, path: &str, line: usize) -> serde_json::Value {
    serde_json::json!({
        "label": "Change 1", "revision": revision, "canComment": true,
        "threads": [{"id": "t1", "path": path, "line": line, "unresolved": true,
            "comments": [{"id": "c1", "author": "Ann", "text": "Why?"}]}]
    })
}

/// A repository with one committed file, and the commit's hash.
pub(crate) fn repository(text: &str) -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    let repository = git2::Repository::init(root.path()).unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/a.rs"), text).unwrap();
    let mut index = repository.index().unwrap();
    index.add_path(Path::new("src/a.rs")).unwrap();
    let tree = index.write_tree().unwrap();
    index.write().unwrap();
    let author = git2::Signature::now("Test", "test@example.com").unwrap();
    let tree = repository.find_tree(tree).unwrap();
    let commit = repository
        .commit(
            Some("HEAD"),
            &author,
            &author,
            "One\n\nChange-Id: I123\n",
            &tree,
            &[],
        )
        .unwrap();
    (root, commit.to_string())
}

#[test]
fn remote_addresses_lose_every_credential() {
    for (address, host, path) in [
        (
            "https://user:secret@review.example/a/team/app.git",
            "review.example",
            "a/team/app",
        ),
        (
            "https://secret@Review.Example/app?token=secret#secret",
            "review.example",
            "app",
        ),
        (
            "ssh://secret@review.example:29418/team/app",
            "review.example",
            "team/app",
        ),
        (
            "secret@review.example:team/app.git",
            "review.example",
            "team/app",
        ),
    ] {
        let found = remote("origin", address).unwrap();
        assert_eq!((found.host.as_str(), found.path.as_str()), (host, path));
        assert!(!serde_json::to_string(&found).unwrap().contains("secret"));
    }
    for address in [
        r"C:\secret\repo",
        "C:/secret",
        "/home/secret",
        "file:///secret",
        "../x",
    ] {
        assert!(remote("origin", address).is_none(), "{address}");
    }
}

#[test]
fn repository_facts_include_the_commit_but_no_secrets() {
    let (root, commit) = repository("one\n");
    git2::Repository::open(root.path())
        .unwrap()
        .remote("origin", "https://me:hunter2@review.example/app")
        .unwrap();
    let json = String::from_utf8(repository_info(Some(root.path())).unwrap()).unwrap();
    assert!(json.contains(&commit) && json.contains("Change-Id: I123"));
    assert!(json.contains("review.example"));
    assert!(!json.contains("hunter2") && !json.contains("me:"), "{json}");
    assert!(repository_info(None).is_err());
}

#[test]
fn published_comments_are_validated_and_cleaned() {
    let (root, commit) = repository("one\n");
    for path in [
        "",
        "../a",
        "/a",
        "a/../b",
        "C:/a",
        r"a\b",
        "./../a",
        r"\\host\a",
    ] {
        assert!(
            set(published(&commit, path, 1), root.path()).is_err(),
            "{path}"
        );
    }
    for revision in ["HEAD", "", "main", "../../etc", &"g".repeat(40)] {
        assert!(set(published(revision, "a", 1), root.path()).is_err());
    }
    let mut data = published(&commit, "src/a.rs", 1);
    data["label"] = "Change\u{1b}]0;x\u{7} 1\n2".into();
    data["threads"][0]["comments"][0]["author"] = "Ann\u{202e}\r\nBob".into();
    data["threads"][0]["comments"][0]["text"] = "a\u{1b}[31m\n\u{2066}b".into();
    let cleaned = set(data, root.path()).unwrap();
    let comment = &cleaned.threads[0].comments[0];
    for text in [&cleaned.label, &comment.author, &comment.text] {
        assert!(
            !text.chars().any(|ch| ch != '\n' && ch.is_control()),
            "{text:?}"
        );
        assert!(!text.contains(['\u{202e}', '\u{2066}']), "{text:?}");
    }
    assert!(!cleaned.label.contains('\n') && !comment.author.contains('\n'));
    assert_eq!(comment.text.lines().count(), 2);
    let mut empty = published(&commit, "src/a.rs", 1);
    empty["threads"][0]["comments"] = serde_json::json!([]);
    assert!(set(empty, root.path()).is_err());
}

#[test]
fn lines_follow_local_edits_in_both_directions() {
    let map = LineMap::new("a\nb\nc\nd\n", "new\r\na\r\nb\r\nC\r\nd\r\n");
    assert_eq!(map.to_buffer(0), (1, true));
    assert_eq!(map.to_buffer(1), (2, true));
    assert_eq!(map.to_buffer(3), (4, true));
    let (line, exact) = map.to_buffer(2);
    assert!(line == 3 && !exact);
    assert_eq!(map.to_revision(1), Some(0));
    assert_eq!(map.to_revision(0), None, "a new line is not in the review");
    assert_eq!(
        map.to_revision(3),
        None,
        "a changed line is not in the review"
    );
    let gone = LineMap::new("a\nb\n", "");
    assert!(gone.to_buffer(0).0 == 0 && gone.to_revision(5).is_none());
    assert!(gone.to_buffer(99).0 < gone.buffer_lines);
}

#[test]
fn account_events_are_not_user_actions() {
    assert!(
        !Event::AccountChanged {
            service: "x".into()
        }
        .user_action()
    );
    let reply = Event::Reply {
        thread: "t".into(),
        text: "ok".into(),
        unresolved: false,
    };
    assert!(reply.user_action());
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        serde_json::json!({"kind": "reply", "thread": "t", "text": "ok", "unresolved": false})
    );
}
