//! Compiler settings where the project lives. A compilation database of a
//! large project repeats the same flags for thousands of files and can take
//! tens of megabytes: only its distinct flags are kept and sent on.
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;

/// Larger databases are ignored.
const MAX_DATABASE: u64 = 256 << 20;
const MAX_TEXT: u64 = 1 << 20;
/// Distinct flag sets kept from a database.
const MAX_SETS: usize = 1000;

pub(super) struct Settings {
    /// What the guest receives as this file's contents.
    pub text: String,
    /// Include folders as written, absolute or relative to the project.
    pub include_dirs: Vec<String>,
}

#[derive(Deserialize)]
struct Command<'a> {
    #[serde(borrow, default)]
    directory: Cow<'a, str>,
    #[serde(borrow, default)]
    command: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    arguments: Option<Vec<Cow<'a, str>>>,
}

impl Settings {
    pub fn read(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let database = name == "compile_commands.json";
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > if database { MAX_DATABASE } else { MAX_TEXT } {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let base = path.parent()?.to_string_lossy().replace('\\', "/");
        // A canonical Windows folder has a prefix no build tool writes.
        let base = base.strip_prefix("//?/").unwrap_or(&base).to_owned();
        Some(match name {
            "compile_commands.json" => Self::database(&text)?,
            "compile_flags.txt" => {
                let args: Vec<&str> = text.lines().map(str::trim).collect();
                Self {
                    include_dirs: include_flags(args.iter().copied(), &base),
                    text: text.into_owned(),
                }
            }
            "c_cpp_properties.json" => {
                let root = base.strip_suffix("/.vscode").unwrap_or(&base);
                Self {
                    include_dirs: editor_paths(&text, root),
                    text: text.into_owned(),
                }
            }
            _ => Self {
                include_dirs: build_file(&text, &base, name == "CMakeLists.txt"),
                text: text.into_owned(),
            },
        })
    }

    fn database(text: &str) -> Option<Self> {
        let entries: Vec<Command> =
            serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        let mut sets: Vec<(String, Vec<String>, usize)> = Vec::new();
        let mut index: std::collections::HashMap<(String, Vec<String>), usize> = Default::default();
        let mut dirs = Vec::new();
        let mut seen = HashSet::new();
        for entry in &entries {
            let args: Vec<Cow<str>> = match (&entry.arguments, &entry.command) {
                (Some(args), _) => args.clone(),
                (None, Some(command)) => split(command).into_iter().map(Cow::Owned).collect(),
                _ => continue,
            };
            let kept = relevant(&args);
            let key = (entry.directory.clone().into_owned(), kept);
            if let Some(&at) = index.get(&key) {
                sets[at].2 += 1;
                continue;
            }
            if sets.len() == MAX_SETS {
                continue;
            }
            for dir in include_flags(key.1.iter().map(String::as_str), &key.0) {
                if seen.insert(dir.clone()) {
                    dirs.push(dir);
                }
            }
            index.insert(key.clone(), sets.len());
            sets.push((key.0, key.1, 1));
        }
        let rows: Vec<_> = sets
            .into_iter()
            .map(|(directory, arguments, count)| {
                serde_json::json!({"directory": directory, "arguments": arguments, "count": count})
            })
            .collect();
        Some(Self {
            text: serde_json::to_string(&rows).ok()?,
            include_dirs: dirs,
        })
    }
}

const WITH_VALUE: [&str; 9] = [
    "-isystem",
    "-iquote",
    "-idirafter",
    "--include-directory=",
    "-I",
    "/I",
    "-D",
    "/D",
    "-U",
];

/// The flags that change how a source reads: include folders, macros and the
/// language standard.
fn relevant(args: &[Cow<str>]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_ref();
        if arg.starts_with("-std=") || arg.starts_with("/std:") {
            out.push(arg.to_owned());
        } else if !arg.starts_with("-include")
            && let Some(flag) = WITH_VALUE.iter().find(|f| arg.starts_with(**f))
        {
            out.push(arg.to_owned());
            if arg.len() == flag.len()
                && let Some(value) = args.get(i + 1)
            {
                out.push(value.clone().into_owned());
                i += 1;
            }
        }
        i += 1;
    }
    out
}

fn include_flags<'a>(args: impl Iterator<Item = &'a str>, base: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut pending = false;
    for arg in args {
        let value = if std::mem::take(&mut pending) {
            arg
        } else if let Some(flag) = WITH_VALUE[..6]
            .iter()
            .find(|f| arg.starts_with(**f) && !arg.starts_with("-include"))
        {
            let rest = arg[flag.len()..].trim_start_matches('=');
            if rest.is_empty() {
                pending = true;
                continue;
            }
            rest
        } else {
            continue;
        };
        let dir = absolute(value, base);
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

fn absolute(path: &str, base: &str) -> String {
    let path = path.replace('\\', "/");
    let bytes = path.as_bytes();
    let rooted = path.starts_with('/') || bytes.len() > 2 && bytes[1] == b':';
    let joined = if rooted || base.is_empty() {
        path
    } else {
        format!("{}/{path}", base.trim_end_matches('/'))
    };
    // `..` must not survive: a workspace path is checked part by part.
    super::plain(Path::new(&joined)).map_or(joined, |p| p.to_string_lossy().into_owned())
}

/// Split a command line the way a shell does.
fn split(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"') | None, '\\')
                if chars.peek().is_some_and(|n| matches!(n, '"' | '\\' | ' ')) =>
            {
                word.extend(chars.next());
                started = true;
            }
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if std::mem::take(&mut started) {
                    out.push(std::mem::take(&mut word));
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(word);
    }
    out
}

/// `includePath` entries of VS Code's C/C++ settings.
fn editor_paths(text: &str, root: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("\"includePath\"") {
        rest = &rest[at + 13..];
        let Some(open) = rest.find('[') else { break };
        let Some(close) = rest[open..].find(']').map(|i| open + i) else {
            break;
        };
        for path in rest[open + 1..close].split('"').skip(1).step_by(2) {
            let path = path
                .replace("${workspaceFolder}", root)
                .replace("${workspaceRoot}", root)
                .replace("\\\\", "/");
            let path = path.trim_end_matches("**").trim_end_matches('/');
            if !path.is_empty() && !path.contains("${") {
                let dir = absolute(path, root);
                if !out.contains(&dir) {
                    out.push(dir);
                }
            }
        }
        rest = &rest[close..];
    }
    out
}

/// `-I` flags of a Makefile and include folders of a CMake file. Variables
/// that name the project folder are known; paths built from others are not.
fn build_file(text: &str, base: &str, cmake: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |path: &str| {
        let mut path = path.trim_matches(['"', '\'', ')', '(', ',']).to_owned();
        for own in [
            "${CMAKE_CURRENT_SOURCE_DIR}",
            "${CMAKE_CURRENT_LIST_DIR}",
            "${CMAKE_SOURCE_DIR}",
            "${PROJECT_SOURCE_DIR}",
            "$(CURDIR)",
            "$(PWD)",
            "$(TOP)",
            "$(TOPDIR)",
            "$(ROOT)",
            "$(srcdir)",
            "$(top_srcdir)",
        ] {
            path = path.replace(own, base);
        }
        if path.is_empty() || path.contains('$') {
            return;
        }
        let dir = absolute(&path, base);
        if out.len() < 256 && !out.contains(&dir) {
            out.push(dir);
        }
    };
    if cmake {
        let lower = text.to_ascii_lowercase();
        for (at, _) in lower.match_indices("include_directories(") {
            let from = at + "include_directories(".len();
            let end = text[from..].find(')').map_or(text.len(), |i| from + i);
            let target = lower[..at].ends_with("target_");
            for (i, word) in text[from..end].split_whitespace().enumerate() {
                let keyword = word.len() > 3 && word.bytes().all(|b| b.is_ascii_uppercase());
                if !(keyword || target && i == 0 || word.starts_with("$<")) {
                    add(word);
                }
            }
        }
        return out;
    }
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        if let Some(path) = word.strip_prefix("-I") {
            if path.is_empty() {
                if let Some(next) = words.next() {
                    add(next);
                }
            } else {
                add(path);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_keeps_each_set_of_flags_once() {
        let text = r#"[
          {"directory":"/w/b","file":"a.c","command":"cc -I../inc -DX=1 -DNAME=\\\"q\\\" -c a.c -o a.o"},
          {"directory":"/w/b","file":"b.c","command":"cc -I../inc -DX=1 -DNAME=\\\"q\\\" -c b.c -o b.o"},
          {"directory":"/w/b","file":"c.c","arguments":["cc","-isystem","/ext","-std=c11","-include","x.h","c.c"]}
        ]"#;
        let read = Settings::database(text).unwrap();
        let rows: serde_json::Value = serde_json::from_str(&read.text).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["count"], 2);
        assert_eq!(
            rows[0]["arguments"],
            serde_json::json!(["-I../inc", "-DX=1", "-DNAME=\"q\""])
        );
        assert_eq!(
            rows[1]["arguments"],
            serde_json::json!(["-isystem", "/ext", "-std=c11"])
        );
        let dirs: Vec<String> = read
            .include_dirs
            .iter()
            .map(|d| d.replace('\\', "/"))
            .collect();
        assert_eq!(dirs, ["/w/inc", "/ext"]);
    }

    #[test]
    fn build_files_name_include_folders() {
        let slashes = |v: Vec<String>| v.iter().map(|d| d.replace('\\', "/")).collect::<Vec<_>>();
        assert_eq!(
            slashes(build_file(
                "CFLAGS += -Iinclude -I ../common/include -I$(TOP)/gen -I$(OTHER)/x\n",
                "/w/p",
                false
            )),
            ["/w/p/include", "/w/common/include", "/w/p/gen"]
        );
        assert_eq!(
            slashes(build_file(
                "include_directories(inc)\ntarget_include_directories(app PUBLIC\n  ${CMAKE_CURRENT_SOURCE_DIR}/api\n  $<BUILD_INTERFACE:x>)\n",
                "/w/p",
                true
            )),
            ["/w/p/inc", "/w/p/api"]
        );
        assert_eq!(
            slashes(editor_paths(
                r#"{"configurations":[{"includePath":["${workspaceFolder}/**","${workspaceFolder}/inc","${env:X}/y"]}]}"#,
                "/w/p"
            )),
            ["/w/p", "/w/p/inc"]
        );
    }
}
