use super::*;
use std::fs;

struct Workspace {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Workspace {
    fn new(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let this = Self { _tmp: tmp, root };
        for (path, text) in files {
            this.write(path, text);
        }
        this
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn path(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.root.clone(), |p, part| p.join(part))
    }

    fn name(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// Ask about an open file with its contents on disk.
    fn open(&self, path: &str) -> Ask {
        let text = fs::read_to_string(self.path(path)).unwrap();
        Ask {
            focus: Some(self.path(path)),
            seeds: vec![Seed {
                path: self.path(path),
                includes: super::super::queue::include_lines(&text),
            }],
            patterns: ["*.c", "*.h", "*.cpp", "*.hpp"].map(str::to_owned).to_vec(),
            list_patterns: vec!["*.files".into()],
            settings: vec!["compile_commands.json".into(), "compile_flags.txt".into()],
            budget: 1 << 20,
            patience: 10_000,
            ..Ask::default()
        }
    }

    fn gather(&self, ask: &Ask) -> Answer {
        gather(&self.root, ask, &CancellationToken::new()).unwrap()
    }

    fn sent(&self, answer: &Answer) -> Vec<String> {
        let sent = answer.files.iter().filter(|f| f.text.is_some());
        sent.map(|f| self.name(&f.path)).collect()
    }

    fn scope(&self, answer: &Answer) -> String {
        self.name(&answer.roots[answer.scope.unwrap() as usize].path)
    }

    fn matched(&self, ask: &Ask, look: Look, word: &str) -> Vec<String> {
        let mut ask = ask.clone();
        ask.search = Some(Search {
            look,
            words: vec![word.into()],
        });
        let answer = self.gather(&ask);
        answer.matched.iter().map(|p| self.name(p)).collect()
    }
}

/// Two applications that share a library, and an unrelated project.
fn projects() -> Workspace {
    Workspace::new(&[
        ("app/Makefile", "CFLAGS = -Iinclude -I../common/api\n"),
        (
            "app/src/main.c",
            "#include \"app.h\"\n#include <stdio.h>\nint main(void) { return app_run(); }\n",
        ),
        (
            "app/include/app.h",
            "#include \"log.h\"\nint app_run(void);\n",
        ),
        (
            "app/src/app.c",
            "#include \"app.h\"\nint app_run(void)\n{\n    return log_it(1);\n}\n",
        ),
        ("app/src/other.c", "static int unrelated;\n"),
        ("common/Makefile", "all:\n"),
        ("common/api/log.h", "int log_it(int level);\n"),
        (
            "common/src/log.c",
            "#include \"log.h\"\nint log_it(int level) { return level; }\n",
        ),
        ("tool/Makefile", "all:\n"),
        ("tool/include/app.h", "int tool_run(void);\n"),
        (
            "tool/src/tool.c",
            "#include \"app.h\"\nint tool_run(void) { return log_it(2); }\n",
        ),
    ])
}

#[test]
fn an_open_file_brings_its_include_chain_and_counterpart_only() {
    let ws = projects();
    let ask = ws.open("app/src/main.c");
    let answer = ws.gather(&ask);
    assert_eq!(ws.scope(&answer), "app");
    assert_eq!(ws.sent(&answer), ["app/include/app.h", "common/api/log.h"]);
    let header = answer
        .files
        .iter()
        .find(|f| f.path.ends_with("log.h"))
        .unwrap();
    assert_eq!(ws.name(&answer.roots[header.root as usize].path), "common");
    let main = &answer.files[0];
    let links = main.links.as_ref().unwrap();
    // `<stdio.h>` is not a workspace file.
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].0, "\"app.h");
    assert_eq!(
        ws.name(&answer.targets[links[0].1 as usize]),
        "app/include/app.h"
    );
    // The same header name means another file in another project.
    let answer = ws.gather(&ws.open("tool/src/tool.c"));
    assert_eq!(ws.sent(&answer), ["tool/include/app.h"]);
    // A header brings its source.
    let answer = ws.gather(&ws.open("app/include/app.h"));
    assert_eq!(ws.sent(&answer), ["app/src/app.c", "common/api/log.h"]);
}

#[test]
fn unchanged_files_are_not_sent_again() {
    let ws = projects();
    let mut ask = ws.open("app/src/main.c");
    let answer = ws.gather(&ask);
    ask.have = answer
        .files
        .iter()
        .filter(|f| f.text.is_some())
        .map(|f| {
            (
                f.path.clone(),
                Held {
                    stamp: f.stamp,
                    links: f.links_hash,
                },
            )
        })
        .collect();
    let again = ws.gather(&ask);
    assert!(ws.sent(&again).is_empty());
    let held: Vec<_> = again
        .files
        .iter()
        .filter(|f| f.path != ws.path("app/src/main.c"))
        .collect();
    assert!(held.iter().all(|f| f.links.is_none()));
    ws.write("common/api/log.h", "int log_it(int level, int more);\n");
    fs::remove_file(ws.path("app/include/app.h")).unwrap();
    // Two other programs have a header of that name: neither is meant.
    ws.write("spare/include/app.h", "int spare_run(void);\n");
    ask.fresh = true;
    let changed = ws.gather(&ask);
    assert_eq!(ws.sent(&changed), ["common/api/log.h"]);
    assert_eq!(changed.gone, [ws.path("app/include/app.h")]);
}

#[test]
fn small_answers_continue_with_the_nearest_files_first() {
    let ws = projects();
    let mut ask = ws.open("app/src/main.c");
    ask.budget = 1;
    let first = ws.gather(&ask);
    assert!(first.more);
    assert_eq!(ws.sent(&first), ["app/include/app.h"]);
    let file = first.files.iter().find(|f| f.text.is_some()).unwrap();
    ask.have = vec![(
        file.path.clone(),
        Held {
            stamp: file.stamp,
            links: file.links_hash,
        },
    )];
    let second = ws.gather(&ask);
    assert_eq!(ws.sent(&second), ["common/api/log.h"]);
}

#[test]
fn a_name_is_searched_in_the_project_and_those_it_includes_from() {
    let ws = projects();
    let ask = ws.open("app/src/main.c");
    assert_eq!(
        ws.matched(&ask, Look::Definitions, "app_run"),
        ["app/src/app.c"]
    );
    // Defined in the library the header came from.
    assert_eq!(
        ws.matched(&ask, Look::Definitions, "log_it"),
        ["common/src/log.c"]
    );
    // The tool also uses it, but nothing connects the two.
    let mut uses = ws.matched(&ask, Look::Uses, "log_it");
    uses.sort();
    assert_eq!(
        uses,
        ["app/src/app.c", "common/api/log.h", "common/src/log.c"]
    );
    // From the library's side, open projects that include from it count.
    let mut library = ws.open("common/src/log.c");
    assert_eq!(ws.matched(&library, Look::Uses, "log_it").len(), 2);
    library.seeds.extend(ask.seeds.clone());
    library.seeds.extend(ws.open("tool/src/tool.c").seeds);
    let uses = ws.matched(&library, Look::Uses, "log_it");
    assert!(uses.contains(&"app/src/app.c".into()), "{uses:?}");
    assert!(!uses.contains(&"tool/src/tool.c".into()), "{uses:?}");
    // A definition nowhere near is still found when asked for.
    assert_eq!(
        ws.matched(&ask, Look::Definitions, "tool_run"),
        ["tool/src/tool.c"]
    );
    assert!(ws.matched(&ask, Look::Uses, "tool_run").is_empty());
    assert_eq!(ws.matched(&ask, Look::Text, "APP_R").len(), 3);
    // Every use of a library function, wherever its header is included. The
    // tool only has a name in common with the library.
    ws.write(
        "gui/src/gui.c",
        "#include \"../../common/api/log.h\"\nint gui(void) { return log_it(3); }\n",
    );
    let mut fresh = ask.clone();
    fresh.fresh = true;
    ws.gather(&fresh);
    let mut uses = ws.matched(&ask, Look::Everywhere, "log_it");
    uses.sort();
    assert_eq!(
        uses,
        [
            "app/src/app.c",
            "common/api/log.h",
            "common/src/log.c",
            "gui/src/gui.c"
        ]
    );
    let mut includers = ws.matched(&ask, Look::Includes, "app.h");
    includers.sort();
    assert_eq!(includers, ["app/src/app.c", "app/src/main.c"]);
    let mut headers = ws.matched(&ask, Look::Headers, "*");
    headers.sort();
    assert_eq!(headers, ["app/include/app.h", "common/api/log.h"]);
}

#[test]
fn search_results_come_with_what_they_include() {
    let ws = projects();
    let mut ask = ws.open("app/src/main.c");
    ask.seeds.clear();
    ask.search = Some(Search {
        look: Look::Definitions,
        words: vec!["app_run".into()],
    });
    let answer = ws.gather(&ask);
    assert_eq!(
        ws.sent(&answer),
        ["app/src/app.c", "app/include/app.h", "common/api/log.h"]
    );
}

#[test]
fn projects_are_found_by_their_build_files_and_layout() {
    let ws = Workspace::new(&[
        (".git/HEAD", ""),
        ("make/a/Makefile", ""),
        ("make/a/src/Makefile", ""),
        ("make/a/src/x.c", ""),
        (
            "cmake/CMakeLists.txt",
            "cmake_minimum_required(VERSION 3)\nproject(top C)\n",
        ),
        ("cmake/lib/CMakeLists.txt", "add_library(l x.c)\n"),
        ("cmake/lib/x.c", ""),
        ("bare/src/core/x.c", ""),
        ("loose/x.c", ""),
        ("picked/deep/x.c", ""),
        ("picked/deep/Makefile", ""),
    ]);
    for (file, project) in [
        ("make/a/src/x.c", "make/a"),
        ("cmake/lib/x.c", "cmake"),
        ("bare/src/core/x.c", "bare"),
        ("loose/x.c", ""),
        ("picked/deep/x.c", "picked/deep"),
    ] {
        assert_eq!(ws.scope(&ws.gather(&ws.open(file))), project, "{file}");
    }
    let mut ask = ws.open("picked/deep/x.c");
    ask.picked = vec![Choice::Folder(ws.path("picked"))];
    assert_eq!(ws.scope(&ws.gather(&ask)), "picked");
}

#[test]
fn includes_are_found_through_settings_and_neighbours() {
    let ws = Workspace::new(&[
        ("a/compile_commands.json", ""),
        (
            "a/src/a.c",
            "#include \"gen.h\"\n#include <wires/wire.h>\n#include \"deep/x.h\"\n#include \"missing.h\"\n#include \"table.def\"\n",
        ),
        ("a/src/table.def", "X(1)\n"),
        ("generated/a/gen.h", ""),
        ("a/parts/one/deep/x.h", ""),
        ("libs/net/include/wires/wire.h", ""),
    ]);
    let dir = ws
        .path("a")
        .to_string_lossy()
        .replace("\\\\?\\", "")
        .replace('\\', "/");
    ws.write(
        "a/compile_commands.json",
        &format!(
            "[{{\"directory\":\"{dir}/build\",\"file\":\"a.c\",\"command\":\"cc -I../../generated/a -DON=1 -c a.c\"}}]"
        ),
    );
    let ask = ws.open("a/src/a.c");
    let answer = ws.gather(&ask);
    let mut sent = ws.sent(&answer);
    sent.sort();
    assert_eq!(
        sent,
        [
            "a/parts/one/deep/x.h",
            "a/src/table.def",
            "generated/a/gen.h",
            "libs/net/include/wires/wire.h"
        ]
    );
    // The settings reach the guest once.
    assert_eq!(answer.settings.len(), 1);
    assert!(answer.settings[0].2.contains("-DON=1"));
    let own = &answer.roots[answer.scope.unwrap() as usize];
    assert_eq!(own.settings, [ws.path("a/compile_commands.json")]);
    let mut again = ask;
    again.have_settings = vec![(answer.settings[0].0.clone(), answer.settings[0].1)];
    assert!(ws.gather(&again).settings.is_empty());
}

#[test]
fn definitions_are_told_from_uses() {
    let strong = [
        "int word(int a) { return a; }",
        "static void\nword(void)\n{\n}",
        "int C::word(int a) const noexcept {",
        "C::word() : x(1) {}",
        "auto word(int a) -> std::vector<int> {",
        "#define word 3",
        "#  define word(x) (x)",
        "struct word {",
        "class EXPORT word : public B {",
        "enum class word : int {",
        "typedef unsigned word;",
        "typedef struct {\n int a;\n} word;",
        "using word = int;",
        "int word = 3;",
        "const char *word[] = {",
        "int f(a) { } /* x */ int word(b) /* c */ {",
    ];
    let weak = ["enum e {\n  word,\n  b\n};", "  word = 4,", "  int word;"];
    let none = [
        "x = word(3);",
        "  return word(1);",
        "int word(int a);",
        "extern int word;",
        "struct word;",
        "struct word *p;",
        "// word(x) {",
        "#ifdef word",
        "  if (word(x)) {",
        "  words(1);",
        "a.word(1);",
        "f(word, 1);",
    ];
    let search = Search {
        look: Look::Definitions,
        words: vec!["word".into()],
    };
    let matcher = Matcher::new(&search, false).unwrap();
    for (texts, hit) in [
        (&strong[..], Hit::Strong),
        (&weak[..], Hit::Weak),
        (&none[..], Hit::None),
    ] {
        for text in texts {
            assert_eq!(matcher.bytes(text.as_bytes()), hit, "{text}");
        }
    }
}

#[test]
fn a_national_encoding_does_not_hide_a_source() {
    let ws = Workspace::new(&[("p/Makefile", ""), ("p/a.c", "#include \"b.h\"\n")]);
    fs::write(ws.path("p/b.h"), b"/* gr\xfc\xdfe */\nint b;\n").unwrap();
    let answer = ws.gather(&ws.open("p/a.c"));
    let text = answer.files.iter().find_map(|f| f.text.as_deref()).unwrap();
    assert_eq!(text, "/* gr\u{fc}\u{df}e */\nint b;\n");
}

#[test]
fn remembered_words_never_hide_a_match() {
    let text = "int alpha_1(struct beta *g) { return alpha_1(0x10) + \u{fc}ber; } // delta";
    let words = Words::of(Stamp(1, 2), text.as_bytes());
    for word in [
        "int",
        "alpha_1",
        "beta",
        "g",
        "return",
        "\u{fc}ber",
        "delta",
    ] {
        assert!(words.may_have(word_hash(word.as_bytes())), "{word}");
    }
    let absent = (0..1000).filter(|i| words.may_have(word_hash(format!("other{i}").as_bytes())));
    assert!(absent.count() < 50);
    // A changed file is read again.
    let ws = projects();
    let ask = ws.open("app/src/main.c");
    assert!(ws.matched(&ask, Look::Uses, "brand_new").is_empty());
    ws.write("app/src/other.c", "static int brand_new;\n");
    assert_eq!(
        ws.matched(&ask, Look::Uses, "brand_new"),
        ["app/src/other.c"]
    );
}

#[test]
fn a_change_within_one_tick_of_the_clock_is_seen() {
    let ws = projects();
    let path = ws.path("app/src/other.c");
    let search = Search {
        look: Look::Uses,
        words: vec!["brand_new".into()],
    };
    let matcher = Matcher::new(&search, false).unwrap();
    let read = |text: &str, time, before: Option<&Words>| {
        fs::write(&path, text).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
        let (hit, words) = matcher.file(&path, before, &mut Vec::new(), &mut Vec::new());
        (hit == Hit::Strong, words)
    };
    // Same size and time, as when both writes fall into one tick.
    let now = std::time::SystemTime::now();
    let (hit, words) = read("static int old_name1;\n", now, None);
    assert!(!hit && words.is_none());
    assert!(read("static int brand_new;\n", now, words.as_ref()).0);
    // A file left alone for a while is remembered.
    let old = now - Duration::from_secs(60);
    assert!(read("static int brand_new;\n", old, None).1.is_some());
}

/// A chip whose modules sit in sibling folders with nothing to connect them.
#[test]
fn hardware_units_are_found_by_name_in_the_whole_workspace() {
    let ws = Workspace::new(&[
        (
            "rtl/top/chip.sv",
            "module chip;\n core u_core (.a(1'b0));\nendmodule\n",
        ),
        (
            "rtl/core/core.sv",
            "`include \"defs.svh\"\nmodule core(input a);\n alu #(.W(8)) u_alu(.a);\nendmodule\n",
        ),
        ("rtl/include/defs.svh", "`define W 8\n"),
        (
            "rtl/alu/alu.sv",
            "module alu #(parameter W=1) (input a); endmodule\n",
        ),
        ("build/copy/alu.sv", "module alu; endmodule\n"),
        ("build/gen/regs.sv", "module regs; endmodule\n"),
        ("docs/notes.sv", "// core u_core (a) is the module core\n"),
        ("vhdl/Uart.vhd", "entity Uart is end;\n"),
        (
            "vhdl/top.vhd",
            "architecture a of t is begin\n u: entity work.UART port map (x);\nend;\n",
        ),
    ]);
    let mut ask = ws.open("rtl/core/core.sv");
    ask.hdl = true;
    ask.patterns = ["*.sv", "*.svh", "*.vhd"].map(str::to_owned).to_vec();
    let answer = ws.gather(&ask);
    assert_eq!(ws.scope(&answer), "");
    assert_eq!(ws.sent(&answer), ["rtl/include/defs.svh"]);
    assert_eq!(
        ws.matched(&ask, Look::Instances, "core"),
        ["rtl/top/chip.sv"]
    );
    // Copies in build folders only count when nothing else has the unit.
    assert_eq!(
        ws.matched(&ask, Look::Definitions, "alu"),
        ["rtl/alu/alu.sv"]
    );
    assert_eq!(
        ws.matched(&ask, Look::Definitions, "regs"),
        ["build/gen/regs.sv"]
    );
    // Letter case does not matter, also once the words of a file are known.
    for _ in 0..2 {
        assert_eq!(
            ws.matched(&ask, Look::Definitions, "uart"),
            ["vhdl/Uart.vhd"]
        );
        assert_eq!(ws.matched(&ask, Look::Instances, "Uart"), ["vhdl/top.vhd"]);
    }
    // One question for all modules of a file goes on until each is found.
    let mut many = ask.clone();
    many.search = Some(Search {
        look: Look::Definitions,
        words: ["alu", "chip", "nowhere"].map(str::to_owned).to_vec(),
    });
    let found = ws.gather(&many);
    let found = ws.sent(&found);
    for name in ["rtl/alu/alu.sv", "rtl/top/chip.sv"] {
        assert!(found.contains(&name.to_owned()), "{found:?}");
    }
    assert!(found.iter().all(|p| !p.starts_with("build/")), "{found:?}");
    // A picked folder is loaded as a whole.
    ask.picked = vec![Choice::Folder(ws.path("rtl"))];
    let whole = ws.sent(&ws.gather(&ask));
    for name in ["top/chip.sv", "alu/alu.sv", "include/defs.svh"] {
        assert!(whole.contains(&format!("rtl/{name}")), "{whole:?}");
    }
    assert!(whole.iter().all(|p| p.starts_with("rtl/")), "{whole:?}");
}
