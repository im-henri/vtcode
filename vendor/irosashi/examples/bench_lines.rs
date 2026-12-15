//! Line tokenizing throughput, as an editor uses it: one session per document,
//! every line in order. `cargo run --release --example bench_lines -- rust:path ...`

use irosashi::{Highlighter, StateStack, TokenizeOptions, split_lines};
use std::time::{Duration, Instant};

fn main() -> Result<(), irosashi::Error> {
    let highlighter = Highlighter::new()?;
    let rounds: usize = std::env::var("ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    for argument in std::env::args().skip(1) {
        let (language, path) = argument.split_once(':').expect("language:path");
        let text = std::fs::read_to_string(path).expect("readable file");
        let ranges = split_lines(&text);
        let lines: Vec<&str> = ranges
            .iter()
            .map(|range| text[range.clone()].trim_end_matches(['\n', '\r']))
            .collect();
        let mut best = Duration::MAX;
        let mut tokens = 0;
        let mut stats = None;
        // The first round compiles patterns; later rounds measure scanning.
        for _ in 0..=rounds {
            let mut session = highlighter.session(language)?;
            let mut state: StateStack = session.initial_state();
            let started = Instant::now();
            tokens = 0;
            for (index, line) in lines.iter().enumerate() {
                let result =
                    session.tokenize_line(line, &state, index == 0, TokenizeOptions::default());
                tokens += result.tokens.len();
                state = result.state;
            }
            best = best.min(started.elapsed());
            stats = Some(session.stats());
        }
        let stats = stats.unwrap();
        let per_line = |value: u64| value as f64 / lines.len() as f64;
        println!(
            "{language:<10} {:>6} lines {:>8.2} us/line  tokens/line {:>5.1}  steps {:>5.1}  searches {:>6.1}  cache hits {:>6.1}  injections {:>5.1}  captures {:>5.1}",
            lines.len(),
            best.as_secs_f64() * 1e6 / lines.len() as f64,
            tokens as f64 / lines.len() as f64,
            per_line(stats.scan_steps),
            per_line(stats.pattern_searches),
            per_line(stats.pattern_cache_hits),
            per_line(stats.injection_searches),
            per_line(stats.capture_retokenizations),
        );
    }
    Ok(())
}
