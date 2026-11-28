//! Read-only help windows backed by the installed Vim documentation.

use std::path::{Component, Path};

use super::exec::{self, set_cursor, update_curswant};
use super::text::{Pos, Text};
use super::{Act, Host, OpenTarget, VimState};
use crate::app::TabDropZone;

struct Page {
    name: String,
    text: String,
    cursor: Pos,
}

fn tags(index: &str) -> impl Iterator<Item = (&str, &str)> {
    index.lines().filter_map(|line| {
        let mut fields = line.split('\t');
        Some((fields.next()?, fields.next()?))
    })
}

fn page_in(doc: &Path, topic: &str) -> Option<Page> {
    let index;
    let (tag, filename) = if topic.is_empty() {
        ("", "help.txt")
    } else {
        index = std::fs::read_to_string(doc.join("tags")).ok()?;
        tags(&index)
            .find(|(tag, _)| *tag == topic)
            .or_else(|| tags(&index).find(|(tag, _)| tag.starts_with(topic)))?
    };
    let mut components = Path::new(filename).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return None;
    }
    let text = exec::plain(&std::fs::read_to_string(doc.join(filename)).ok()?);
    let cursor = if tag.is_empty() {
        Pos::default()
    } else {
        let marker = format!("*{tag}*");
        text.lines().enumerate().find_map(|(line, text)| {
            let start = text.find(&marker)?;
            Some(Pos::new(line, text[..start].chars().count()))
        })?
    };
    Some(Page {
        name: filename.into(),
        text,
        cursor,
    })
}

pub(crate) fn completions(prefix: &str) -> Vec<String> {
    let Some(root) = super::runtime::root() else {
        return Vec::new();
    };
    let Ok(index) = std::fs::read_to_string(root.join("doc/tags")) else {
        return Vec::new();
    };
    tags(&index)
        .map(|(tag, _)| tag)
        .filter(|tag| tag.starts_with(prefix))
        .map(str::to_owned)
        .collect()
}

pub(crate) fn open(
    vim: &mut VimState,
    host: &mut dyn Host,
    topic: &str,
    vertical: bool,
) -> Result<(), String> {
    let page = super::runtime::root()
        .and_then(|root| page_in(&root.join("doc"), topic))
        .or_else(|| {
            topic.is_empty().then(|| Page {
                name: "Vim mode help".into(),
                text: include_str!("../../docs/vim-mode.md").into(),
                cursor: Pos::default(),
            })
        })
        .ok_or_else(|| format!("E149: Sorry, no help for {topic}"))?;

    let mut reuse = host.ed_ref().is_some_and(|ed| ed.vim_buf.help_window);
    if !reuse
        && !vertical
        && let Some(nav_id) = vim.help_window
    {
        reuse = host
            .act(Act::JumpTo {
                nav_id,
                pos: Pos::default(),
                path: None,
            })
            .is_ok()
            && host.ed_ref().is_some_and(|ed| ed.vim_buf.help_window);
    }
    if !reuse {
        let split = if vertical {
            TabDropZone::Right
        } else {
            TabDropZone::Top
        };
        host.act(Act::Open {
            target: OpenTarget::Empty,
            split: Some(split),
        })?;
    }

    let Some(ed) = host.ed() else {
        return Ok(());
    };
    ed.begin_document_edit();
    ed.rope = page.text.as_str().into();
    ed.vim_buf = super::BufState {
        help_window: true,
        ..Default::default()
    };
    ed.content_version += 1;
    ed.cached_wrapped_total = None;
    ed.cached_row_offsets = None;
    ed.clear_stale_folds();
    ed.record_saved_snapshot(ed.rope.clone());
    ed.suggested_file_name = Some(page.name);
    ed.set_read_only(true);
    ed.end_document_edit();
    set_cursor(ed, page.cursor);
    ed.scroll_offset = page.cursor.line;
    ed.wrap_scroll_offset = 0;
    update_curswant(vim, ed);
    vim.help_window = Some(ed.navigation_id);
    Ok(())
}

/// Tags in the help text are delimited by vertical bars.
pub(crate) fn follow_link(vim: &mut VimState, host: &mut dyn Host) -> bool {
    let Some(ed) = host.ed_ref().filter(|ed| ed.vim_buf.help_window) else {
        return false;
    };
    let text = Text::new(&ed.rope).line_chars(ed.cursor_line);
    let mut links = text.split_inclusive(|&ch| ch == '|');
    let mut end = 0;
    while let Some(before) = links.next() {
        end += before.len();
        let Some(link) = links.next() else { break };
        if ed.cursor_col >= end.saturating_sub(1)
            && ed.cursor_col < end + link.len()
            && let Some(name) = link.strip_suffix(&['|'])
        {
            let name: String = name.iter().collect();
            if let Err(error) = open(vim, host, &name, false) {
                vim.set_error(error);
            }
            return true;
        }
        end += link.len();
    }
    vim.set_error("E426: Tag not found");
    true
}

#[cfg(test)]
#[test]
fn help_lookup_uses_exact_tags_and_opens_at_the_anchor() {
    let doc = tempfile::tempdir().unwrap();
    std::fs::write(
        doc.path().join("tags"),
        "win\tindex.txt\t/*win*\nw\tmotion.txt\t/*w*\n",
    )
    .unwrap();
    std::fs::write(
        doc.path().join("motion.txt"),
        "Heading\n  words forward *w*\n",
    )
    .unwrap();
    let page = page_in(doc.path(), "w").unwrap();
    assert_eq!(page.name, "motion.txt");
    assert_eq!(page.cursor, Pos::new(1, 16));
}
