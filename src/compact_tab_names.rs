use std::borrow::Cow;

use rustc_hash::{FxHashMap, FxHashSet};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const NAME_WIDTH: usize = 12;

pub(super) struct Title<'a> {
    pub id: u64,
    pub text: Cow<'a, str>,
    pub filename: bool,
}

pub(super) fn single_line(text: Cow<'_, str>) -> Cow<'_, str> {
    if !text.chars().any(char::is_control) {
        return text;
    }
    let mut visible = String::new();
    for ch in text.chars() {
        if ch.is_control() {
            visible.extend(ch.escape_default());
        } else {
            visible.push(ch);
        }
    }
    Cow::Owned(visible)
}

/// Plan names for the whole strip so scrolling and reordering do not change
/// which text identifies each tab.
pub(super) fn shorten(titles: &[Title<'_>]) -> Vec<String> {
    let mut candidates: FxHashMap<String, Vec<usize>> = FxHashMap::default();
    for (index, title) in titles.iter().enumerate() {
        let text = title.text.as_ref();
        let candidate = if text.width() <= NAME_WIDTH {
            text.to_owned()
        } else if title.filename {
            filename_tail(text)
        } else {
            crate::ui_performance::clip_middle(text, NAME_WIDTH)
        };
        candidates.entry(candidate).or_default().push(index);
    }

    let stable_order = |index: usize| (titles[index].text.as_ref(), titles[index].id);
    let mut labels = vec![String::new(); titles.len()];
    let mut used = FxHashSet::default();
    let mut conflicts = Vec::new();
    for (candidate, mut indexes) in candidates {
        if indexes.len() == 1 {
            used.insert(candidate.clone());
            labels[indexes[0]] = candidate;
            continue;
        }
        indexes.sort_unstable_by_key(|&index| stable_order(index));
        // A complete short name has priority over an abbreviation of another tab.
        let keep = indexes
            .iter()
            .copied()
            .find(|&index| titles[index].text == candidate);
        if let Some(index) = keep {
            used.insert(candidate.clone());
            labels[index] = candidate;
        }
        for (position, &index) in indexes.iter().enumerate() {
            if keep == Some(index) {
                continue;
            }
            let text = titles[index].text.as_ref();
            // In sorted order, one of the two neighbours shares the longest
            // prefix with this title. Keep the first grapheme that differs.
            let different_at = [position.checked_sub(1), Some(position + 1)]
                .into_iter()
                .flatten()
                .filter_map(|other| indexes.get(other))
                .map(|&other| common_prefix_bytes(text, &titles[other].text))
                .max()
                .unwrap_or(0);
            conflicts.push((index, different_at));
        }
    }

    conflicts.sort_unstable_by_key(|&(index, _)| stable_order(index));
    let mut number = 1u32;
    for (index, different_at) in conflicts {
        let title = &titles[index];
        let label = differing_part(title, different_at);
        labels[index] = if used.insert(label.clone()) {
            label
        } else {
            // Identical titles or another collision in a very small label
            // need a number. Reserve the suffix before shortening the text.
            loop {
                let suffix = format!("·{number}");
                number += 1;
                let text =
                    crate::ui_performance::clip_middle(&title.text, NAME_WIDTH - suffix.width());
                let candidate = format!("{text}{suffix}");
                if used.insert(candidate.clone()) {
                    break candidate;
                }
            }
        };
    }
    labels
}

fn is_word_separator(ch: char) -> bool {
    matches!(ch, '_' | '-' | ' ')
}

fn tail_start(text: &str, width: usize) -> usize {
    let mut cells = 0;
    let mut start = text.len();
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        cells += grapheme.width();
        if cells > width {
            break;
        }
        start = index;
    }
    start
}

fn filename_tail(text: &str) -> String {
    let start = tail_start(text, NAME_WIDTH - 1);
    let tail = &text[start..];
    let stem = tail.rsplit_once('.').map_or(tail, |(stem, _)| stem);
    let tail = stem
        .find(is_word_separator)
        .filter(|_| !text[..start].ends_with(is_word_separator))
        .map(|boundary| stem[boundary..].trim_start_matches(is_word_separator))
        .filter(|part| !part.is_empty())
        .map_or(tail, |part| &tail[stem.len() - part.len()..]);
    format!("…{tail}")
}

fn common_prefix_bytes(left: &str, right: &str) -> usize {
    left.graphemes(true)
        .zip(right.graphemes(true))
        .take_while(|(left, right)| left == right)
        .map(|(grapheme, _)| grapheme.len())
        .sum()
}

fn differing_part(title: &Title<'_>, at: usize) -> String {
    let text = title.text.as_ref();
    if text.width() <= NAME_WIDTH || at >= text.len() {
        return crate::ui_performance::clip_middle(text, NAME_WIDTH);
    }
    let extension_start = text
        .rfind('.')
        .filter(|&dot| title.filename && at < dot && text[dot..].width() <= 5)
        .unwrap_or(text.len());
    let (stem, extension) = text.split_at(extension_start);
    let room = NAME_WIDTH - extension.width() - 2;
    let start = tail_start(&stem[..at], room / 3);
    let mut end = start;
    let mut cells = 0;
    for grapheme in stem[start..].graphemes(true) {
        cells += grapheme.width();
        if cells > room {
            break;
        }
        end += grapheme.len();
    }
    let before = if start > 0 { "…" } else { "" };
    let after = if end < stem.len() { "…" } else { "" };
    format!("{before}{}{after}{extension}", &stem[start..end])
}
