use super::*;

fn sides(old: &str, new: &str) -> (String, String) {
    let note = note(old, new).unwrap();
    (note.old, note.new)
}

/// Every byte is a token of its own, so that tokens can be read in tests.
fn bytes() -> Subwords {
    Subwords::new(Vec::new()).unwrap()
}

fn shown(tokens: &[u16]) -> String {
    tokens
        .iter()
        .map(|&token| match token {
            DEFINITION => '§',
            EDIT => '«',
            BECOMES => '»',
            byte => byte as u8 as char,
        })
        .collect()
}

#[test]
fn a_note_holds_the_change_and_a_few_words_around_it() {
    assert_eq!(
        sides("    getUser(id)\n", "    getUser(id, ctx)\n"),
        ("getUser(id)".into(), "getUser(id, ctx)".into())
    );
    // Whole words differ, and the context is short.
    assert_eq!(
        sides(
            "let the_first_value = compute_the_total(width) + something_else_entirely;\n",
            "let the_first_value = compute_the_total(height) + something_else_entirely;\n",
        ),
        (
            "= compute_the_total(width) +".into(),
            "= compute_the_total(height) +".into()
        )
    );
    assert_eq!(
        sides("", "fn new() {\n    go();\n}\n"),
        (String::new(), "fn new() {\n    go();\n}".into())
    );
    assert_eq!(sides("gone();\n", ""), ("gone();".into(), String::new()));
    // Blanks alone are no change, and any text may be changed.
    assert_eq!(note("a  b\n", "    a b\n"), None);
    assert_eq!(sides("naïve été\n", "naïve hiver\n").1, "naïve hiver");
    for (old, new) in [("é", "è"), ("日本", "日本語"), ("aa", "a"), ("\n\n", "x\n")] {
        note(old, new);
        note(new, old);
    }
}

#[test]
fn changes_are_found_line_by_line() {
    let old = "a\nrun(x);\nrun(y);\nb\nc\nd\n";
    let new = "a\nrun(x, 1);\nrun(y, 1);\nb\nc\nnew\nd\n";
    let found = changes(old, new).unwrap();
    let summary: Vec<_> = found
        .iter()
        .map(|change| (change.to.clone(), change.old.as_str(), change.new.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            (1..2, "run(x);\n", "run(x, 1);\n"),
            (2..3, "run(y);\n", "run(y, 1);\n"),
            (5..6, "", "new\n"),
        ]
    );
    assert_eq!(changes(old, old).unwrap(), []);
    // Nobody types this much at once.
    assert!(changes("", &"line\n".repeat(MAX_CHANGED_LINES + 1)).is_none());
}

#[test]
fn changes_are_in_order_and_lead_to_the_new_text() {
    let mut random = 1u64;
    let mut next = |count: u64| {
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        (random >> 33) % count
    };
    for _ in 0..3000 {
        // Few different lines, so that many of them repeat.
        let mut text = |most: u64| -> String {
            (0..next(most))
                .map(|_| ["a\n", "b\n", "c\n", "\n", "a b\n"][next(5) as usize])
                .collect()
        };
        let (old, new) = (text(14), text(14));
        let (a, b): (Vec<&str>, Vec<&str>) = (
            old.split_inclusive('\n').collect(),
            new.split_inclusive('\n').collect(),
        );
        let mut made = String::new();
        let (mut line, mut new_line) = (0, 0);
        for change in changes(&old, &new).unwrap() {
            assert!(change.from.start >= line && change.to.start >= new_line);
            made.push_str(&a[line..change.from.start].concat());
            assert_eq!(a[change.from.clone()].concat(), change.old);
            assert_eq!(b[change.to.clone()].concat(), change.new);
            made.push_str(&change.new);
            (line, new_line) = (change.from.end, change.to.end);
        }
        made.push_str(&a[line..].concat());
        assert_eq!(made, new, "{old:?}");
    }
}

#[test]
fn edit_notes_merge_what_repeats_and_end_with_the_latest() {
    let subwords = bytes();
    let mut cache = Cache::default();
    let notes: Vec<Note> = [
        ("b = f(x)\n", "b = f(x, 1)\n"),
        ("a = f(y)\n", "a = f(y, 1)\n"),
        ("old\n", "new\n"),
    ]
    .iter()
    .filter_map(|(old, new)| note(old, new))
    .collect();
    let tokens = edit_tokens(&subwords, &mut cache, &notes, 256);
    assert_eq!(shown(&tokens), "«old»new«b = f(x)»b = f(x, 1)");
    // What does not fit is left out whole.
    let tokens = edit_tokens(&subwords, &mut cache, &notes, 28);
    assert_eq!(shown(&tokens), "«b = f(x)»b = f(x, 1)");
    // Text cannot pass for a mark.
    let odd = [note("a\u{2}b\n", "c\u{3}d\u{1}\n").unwrap()];
    let tokens = edit_tokens(&subwords, &mut cache, &odd, 256);
    assert_eq!(shown(&tokens), "«ab»cd");
}

#[test]
fn the_old_side_of_an_edit_is_never_recalled() {
    let tokens = [DEFINITION, 50, 51, EDIT, 60, 61, BECOMES, 70, 71, EDIT, 60];
    assert_eq!(
        recallable(&tokens),
        [
            false, true, false, false, false, false, false, true, false, false, false
        ]
    );
}

#[test]
fn edits_are_noticed_but_not_what_is_typed_at_the_caret() {
    let mut history = History::default();
    let notes = |history: &History| -> Vec<(String, String)> {
        history
            .notes()
            .into_iter()
            .map(|note| (note.old, note.new))
            .collect()
    };
    let pair = |old: &str, new: &str| (old.to_owned(), new.to_owned());
    let text = |first: &str, last: &str| format!("{first}\na\nb\nc\nd\ne\n{last}\n");
    history.observe(1, &text("f(x)", "f(y)"), 0);
    assert!(notes(&history).is_empty());
    // Typed letter by letter, with the caret on the line.
    for typed in ["f(x,)", "f(x, n)", "f(x, new)"] {
        history.observe(1, &text(typed, "f(y)"), 0);
        assert!(notes(&history).is_empty());
    }
    // The caret leaves: it is one edit.
    let version = history.version;
    history.observe(1, &text("f(x, new)", "f(y)"), 6);
    assert!(history.version > version);
    assert_eq!(notes(&history), [pair("f(x)", "f(x, new)")]);
    // The next edit is far away; the first one is kept.
    history.observe(1, &text("f(x, new)", "f(y, n)"), 6);
    assert_eq!(notes(&history), [pair("f(x)", "f(x, new)")]);
    // In another document both are known, the latest first.
    history.observe(2, "other\n", 0);
    assert_eq!(
        notes(&history),
        [pair("f(y)", "f(y, n)"), pair("f(x)", "f(x, new)")]
    );
    // Back in the first document, undoing the first edit leaves no note.
    history.observe(1, &text("f(x)", "f(y, n)"), 0);
    history.observe(2, "other\nmore\n", 5);
    assert_eq!(notes(&history), [pair("", "more"), pair("f(y)", "f(y, n)")]);
    // A file replaced from outside was not edited.
    history.observe(2, &"line\n".repeat(400), 0);
    history.observe(3, "", 0);
    assert_eq!(
        notes(&history),
        [pair("", "more"), pair("f(y)", "f(y, n)")][1..]
    );
}

#[test]
fn lines_added_above_move_the_edits_below_along() {
    let mut history = History::default();
    let body = "a\nb\nc\nd\n";
    history.observe(1, body, 2);
    history.observe(1, "a\nb\nc changed\nd\n", 2);
    history.observe(1, "a\nnew\nb\nc changed\nd\n", 0);
    let document = history.documents.last().unwrap();
    assert_eq!(document.region, Some(1..4));
    assert_eq!(document.changes().len(), 2);
}

#[test]
fn definitions_are_found_in_many_languages() {
    let cases = [
        (
            "Point",
            "pub struct Point {\n    pub x: i32,\n    // Up.\n    pub y: i32,\n}\n",
            "pub struct Point {\n  pub x: i32,\n  pub y: i32,",
        ),
        (
            "area",
            "pub(crate) fn area(\n    width: u32,\n    height: u32,\n) -> u32 {\n",
            "pub(crate) fn area(width: u32, height: u32,) -> u32",
        ),
        (
            "load",
            "async def load(path, mode='r'):\n    pass\n",
            "async def load(path, mode='r')",
        ),
        (
            "Shape",
            "class Shape(Base):\n    \"\"\"Doc.\"\"\"\n    def area(self):\n        return 0\n    def name(self):\n        pass\n",
            "class Shape(Base):\n  def area(self):\n  def name(self):",
        ),
        (
            "Run",
            "func (s *Server) Run(port int) error {\n",
            "func (s *Server) Run(port int) error",
        ),
        (
            "Server",
            "type Server struct {\n\tPort int\n\tName string\n}\n",
            "type Server struct {\n  Port int\n  Name string",
        ),
        (
            "total",
            "static int total(int a, int b)\n{\n",
            "static int total(int a, int b)",
        ),
        ("pick", "export const pick = (a, b) => {\n", ""),
        (
            "pick",
            "const pick = (a, b) => {\n",
            "const pick = (a, b) =>",
        ),
        ("render", "  render(props) {\n", "render(props)"),
        (
            "User",
            "export interface User extends Base {\n  id: string;\n  name: string;\n}\n",
            "export interface User extends Base {\n  id: string;\n  name: string;",
        ),
    ];
    for (name, text, card) in cases {
        let found = Definitions::of(text);
        if card.is_empty() {
            assert_eq!(found.cards(name).len(), 0, "{text}");
        } else {
            assert_eq!(found.cards(name), [card], "{text}");
        }
    }
    // Uses, statements and prose define nothing.
    for text in [
        "    if (ready(now)) {\n",
        "    return make(a) {\n",
        "let value = make(a, b);\n",
        "while (next(it)) {\n",
        "// fn hidden(a) {\n",
        "The type of thing that happens.\n",
        "We class these as errors.\n",
        "<div class=\"wide\">\n",
        "other.call(function () {\n",
        "describe('it', function () {\n",
        "    Some(value) => {\n",
        "pub(crate) mod inner {\n",
        "  send: function (value) {\n",
        "",
        "{\n",
        "(\n",
    ] {
        let found = Definitions::of(text);
        assert!(found.by_name.is_empty(), "{text} {:?}", found.by_name);
    }
}

#[test]
fn cards_are_for_names_out_of_view_and_the_nearest_name_comes_last() {
    let subwords = bytes();
    let mut cache = Cache::default();
    let text = "fn first(a: u8) {\n}\nfn second(b: u8) {\n}\n";
    let here = Definitions::of(text);
    let other = Definitions::of("fn second(other: u8) {}\nfn third() {}\n");
    let near = "first(1);\nthird();\nsecond(2);\nlet x = ";
    let mut cards = |seen: Range<usize>, most: usize| {
        let sources = [
            Source {
                definitions: &here,
                seen,
            },
            Source {
                definitions: &other,
                seen: 0..0,
            },
        ];
        shown(&definition_tokens(
            &subwords, &mut cache, near, &sources, most,
        ))
    };
    assert_eq!(
        cards(0..0, 200),
        "§fn first(a: u8)§fn third() {}§fn second(b: u8)"
    );
    // What is in view needs no card, wherever else it is defined.
    assert_eq!(cards(0..usize::MAX, 200), "§fn third() {}");
    assert_eq!(cards(0..0, 20), "§fn second(b: u8)");
    assert_eq!(super::near("one\ntwo\nthree", 8), "three");
    assert_eq!(super::near("one", 8), "one");
}

#[test]
fn shared_lines_are_whole_and_never_overlap() {
    let cases = [
        ("a\nb\nc\n", "a\nx\nc\n", (2, 2)),
        ("a\nb", "a\nb", (3, 0)),
        ("a\na\n", "a\n", (2, 0)),
        ("", "a\n", (0, 0)),
        ("ab\nc\n", "b\nc\n", (0, 2)),
        ("x\nsame", "y\nsame", (0, 4)),
        ("é\nè\n", "é\né\n", (3, 0)),
    ];
    for (old, new, expected) in cases {
        assert_eq!(shared_lines(old, new), expected, "{old:?} {new:?}");
    }
    // Long texts are compared in steps.
    let long = "some line of text\n".repeat(100);
    let (old, new) = (format!("{long}old\n{long}"), format!("{long}new\n{long}"));
    assert_eq!(shared_lines(&old, &new), (long.len(), long.len()));
    assert_eq!(
        (
            line_count(""),
            line_count("a"),
            line_count("a\n"),
            line_count("a\nb")
        ),
        (0, 1, 1, 2)
    );
}

#[test]
#[ignore = "prints times"]
fn time_a_letter_typed_in_a_large_file() {
    let line = "    let value = compute_something(first, second);\n";
    let half = line.repeat(250 * 1024 / line.len());
    let text = |typed: usize| format!("{half}    call({})\n{half}", "x".repeat(typed));
    let caret = line_count(&half);
    let mut history = History::default();
    history.observe(1, &text(0), caret);
    let (mut watching, mut noting) = (Vec::new(), Vec::new());
    for typed in 1..60 {
        let now = text(typed);
        let started = std::time::Instant::now();
        history.observe(1, &now, caret);
        watching.push(started.elapsed().as_secs_f64() * 1e3);
        let started = std::time::Instant::now();
        assert!(history.notes().is_empty());
        noting.push(started.elapsed().as_secs_f64() * 1e3);
    }
    let started = std::time::Instant::now();
    let found = Definitions::of(&text(1));
    let defining = started.elapsed().as_secs_f64() * 1e3;
    assert!(found.by_name.is_empty());
    watching.sort_by(f64::total_cmp);
    noting.sort_by(f64::total_cmp);
    println!(
        "a letter in {} KB: watching {:.2} ms, noting {:.2} ms; finding definitions {defining:.2} ms",
        text(1).len() / 1024,
        watching[30],
        noting[30],
    );
}
