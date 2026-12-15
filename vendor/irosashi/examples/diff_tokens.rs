//! Prints one hash per (language, file) of every token's range and scope names,
//! and of the advance_line states. Used to compare two builds of the tokenizer.
//! Args: corpus files. Every language tokenizes every file.

use irosashi::{Highlighter, TokenizeOptions, split_lines};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

fn main() -> Result<(), irosashi::Error> {
    let highlighter = Highlighter::new()?;
    let files: Vec<(String, String)> = std::env::args()
        .skip(1)
        .filter_map(|path| Some((path.clone(), std::fs::read_to_string(&path).ok()?)))
        .collect();
    let mut languages = highlighter.languages();
    languages.sort();
    let only = std::env::var("ONLY").ok();
    for language in languages {
        if only.as_ref().is_some_and(|only| *only != language) {
            continue;
        }
        let Ok(mut session) = highlighter.session(&language) else {
            println!("{language} no-session");
            continue;
        };
        for (path, text) in &files {
            let mut hasher = DefaultHasher::new();
            let mut state = session.initial_state();
            let mut advanced = session.initial_state();
            for (index, range) in split_lines(text).into_iter().enumerate().take(3000) {
                let line = text[range].trim_end_matches(['\n', '\r']);
                let result =
                    session.tokenize_line(line, &state, index == 0, TokenizeOptions::default());
                for token in &result.tokens {
                    (token.start, token.end).hash(&mut hasher);
                    session.scope_names(token.scopes).hash(&mut hasher);
                }
                state = result.state;
                advanced =
                    session.advance_line(line, &advanced, index == 0, TokenizeOptions::default());
                if std::env::var_os("VERBOSE").is_some() {
                    println!("{index} {:x}", hasher.finish());
                }
            }
            (advanced == state).hash(&mut hasher);
            println!("{language} {path} {:x}", hasher.finish());
        }
    }
    Ok(())
}
