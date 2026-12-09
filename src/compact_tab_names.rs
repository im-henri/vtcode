use std::borrow::Cow;

use rustc_hash::{FxHashMap, FxHashSet};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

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
pub(super) fn shorten(titles: &[Title<'_>], width: usize) -> Vec<String> {
    shorten_with_differences(titles, width).0
}

pub(super) fn shorten_with_differences(
    titles: &[Title<'_>],
    width: usize,
) -> (Vec<String>, Vec<(usize, usize)>) {
    let mut candidates: FxHashMap<String, Vec<usize>> = FxHashMap::default();
    for (index, title) in titles.iter().enumerate() {
        candidates
            .entry(abbreviate(title, width))
            .or_default()
            .push(index);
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
    let mut number = 1usize;
    for &(index, different_at) in &conflicts {
        let title = &titles[index];
        let label = differing_part(title, different_at, width, 0);
        labels[index] = if used.insert(label.clone()) {
            label
        } else {
            // Identical titles or another collision in a very small label
            // need a number. Reserve the suffix before shortening the text.
            loop {
                let digits = number.to_string();
                if digits.len() > width {
                    // A very small width can run out of distinct numbers.
                    break label;
                }
                number += 1;
                let candidate = if digits.len() == width {
                    digits
                } else {
                    let text = abbreviate(title, width - digits.len() - 1);
                    format!("{text}·{digits}")
                };
                if used.insert(candidate.clone()) {
                    break candidate;
                }
            }
        };
    }
    (labels, conflicts)
}

pub(super) fn fit_title<'a>(
    title: &'a Title<'_>,
    compact: Cow<'a, str>,
    difference: Option<usize>,
    width: usize,
) -> Cow<'a, str> {
    let text = title.text.as_ref();
    if text.width() <= width {
        return Cow::Borrowed(text);
    }
    if width == compact.width() {
        return compact;
    }
    if let Some(at) = difference.filter(|&at| at < text.len())
        && width > 0
    {
        let left = leading_graphemes(text, (width - 1).div_ceil(2)).len();
        let right = tail_start(text, (width - 1) / 2);
        let word_end = text[at..]
            .find(is_title_separator)
            .map_or(text.len(), |separator| at + separator);
        if at < right && (at >= left || word_end > left) {
            // A wider label can still hide the one part that identifies the
            // file. Keep that part visible through the resize.
            let context = text[..at]
                .rsplit(is_title_separator)
                .next()
                .unwrap_or_default()
                .width();
            return Cow::Owned(differing_part(title, at, width, context));
        }
    }
    if width < compact.width() {
        return Cow::Owned(abbreviate(title, width));
    }
    Cow::Owned(crate::ui_performance::clip_middle(text, width))
}

fn abbreviate(title: &Title<'_>, width: usize) -> String {
    let text = title.text.as_ref();
    if width == 0 {
        return String::new();
    }
    if text.width() <= width {
        return text.to_owned();
    }
    if !title.filename {
        return crate::ui_performance::clip_middle(text, width);
    }
    let prefix = leading_graphemes(text, width - 1);
    if prefix.is_empty() {
        let first = leading_graphemes(text, width);
        return if first.is_empty() { "…" } else { first }.to_owned();
    }
    format!("{prefix}…")
}

fn is_word_separator(ch: char) -> bool {
    matches!(ch, '_' | '-' | ' ')
}

fn is_title_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '_' | '-' | '.' | '/' | '\\' | '(' | ')')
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

fn leading_graphemes(text: &str, width: usize) -> &str {
    let mut cells = 0;
    for (index, glyph) in text.grapheme_indices(true) {
        cells += glyph.width();
        if cells > width {
            return &text[..index];
        }
    }
    text
}

fn common_prefix_bytes(left: &str, right: &str) -> usize {
    left.graphemes(true)
        .zip(right.graphemes(true))
        .take_while(|(left, right)| left == right)
        .map(|(grapheme, _)| grapheme.len())
        .sum()
}

fn differing_part(title: &Title<'_>, at: usize, width: usize, preferred_context: usize) -> String {
    let text = title.text.as_ref();
    if text.width() <= width || at >= text.len() {
        return abbreviate(title, width);
    }
    let changed = text[at..]
        .graphemes(true)
        .next()
        .map_or(0, |glyph| glyph.width());
    if changed > width {
        return abbreviate(title, width);
    }
    let extension_start = text
        .rfind('.')
        .filter(|&dot| {
            let extension_width = text[dot..].width();
            title.filename
                && at < dot
                && extension_width <= 5
                && width >= extension_width + changed + 2
        })
        .unwrap_or(text.len());
    let (stem, extension) = text.split_at(extension_start);
    let available = width - extension.width();
    let leading_ellipsis = at > 0 && available > changed;
    let room = available - usize::from(leading_ellipsis);
    let remaining = stem[at..].width();
    let preferred_context = preferred_context.min(room - changed);
    let trailing_ellipsis = remaining > room - preferred_context && room > changed;
    let room = room - usize::from(trailing_ellipsis);
    let natural_context = if remaining <= room {
        room - remaining
    } else {
        (room / 3).min(room - changed)
    };
    let context = natural_context.max(preferred_context).min(room - changed);
    let mut start = tail_start(&stem[..at], context);
    // Drop a partial leading word when there is a visible word boundary.
    if title.filename
        && start > 0
        && !stem[..start].ends_with(is_word_separator)
        && let Some(boundary) = stem[start..at].find(is_word_separator)
    {
        let tail = &stem[start + boundary..at];
        start += boundary + tail.len() - tail.trim_start_matches(is_word_separator).len();
    }
    let before = if leading_ellipsis && start > 0 {
        "…"
    } else {
        ""
    };
    let part = leading_graphemes(&stem[start..], room);
    let after = if trailing_ellipsis { "…" } else { "" };
    format!("{before}{part}{after}{extension}")
}
