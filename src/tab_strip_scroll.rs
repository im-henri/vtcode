//! Horizontal cell scrolling shared by active-tab reveal and manual panning.
use std::{hash::BuildHasher, time::Instant};

use unicode_width::UnicodeWidthStr;

use super::{App, CloseButton, DockTabVisual, Rect, TabBarHits, TabLabels, tab_label_width};
use crate::app::Tab;
use crate::settings::DockTabAlignment;

#[path = "tab_dock.rs"]
mod dock;
pub(crate) use dock::{
    State as DockTabState, changes_chrome as dock_changes_chrome,
    draw_breadcrumb_drop as draw_dock_breadcrumb_drop, next_wait as dock_next_wait,
};

const MAX_RESTING_TAB_WIDTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StripScroll {
    pub(crate) anchor: u64,
    pub(crate) columns: usize,
    pub(crate) manual: bool,
}

pub(super) fn group_state(
    app: &App,
    group: usize,
) -> Option<(&[Tab], usize, usize, Option<StripScroll>)> {
    if group == app.active_group && app.groups.get(group).is_none_or(|g| g.tabs.is_empty()) {
        Some((
            &app.tabs,
            app.active_tab,
            app.tab_scroll_offset,
            app.tab_strip_scroll,
        ))
    } else {
        app.groups.get(group).map(|g| {
            (
                g.tabs.as_slice(),
                g.active_tab,
                g.tab_scroll_offset,
                g.tab_strip_scroll,
            )
        })
    }
}

pub(crate) fn position(app: &App, group: usize) -> Option<StripScroll> {
    let (tabs, active, _, scroll) = group_state(app, group)?;
    scroll.filter(|scroll| {
        tabs.get(active)
            .is_some_and(|tab| tab.editor.navigation_id == scroll.anchor)
    })
}

#[derive(Clone, Copy, Hash)]
enum Kind {
    Tab {
        index: usize,
        id: u64,
        full_width: usize,
        min_width: usize,
        closable: bool,
    },
    Group(u64),
    New,
}

#[derive(Hash)]
struct Item {
    kind: Kind,
    start: usize,
    width: usize,
}

struct Strip {
    items: Vec<Item>,
    width: usize,
    prefix: u16,
    new_button_width: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    area: Rect,
    viewport: Rect,
    desk: u64,
    geometry: u64,
    columns: usize,
    left: usize,
    right: usize,
    alignment: DockTabAlignment,
}

impl View {
    fn inset(self, strip_width: usize) -> usize {
        match self.alignment {
            DockTabAlignment::Center => {
                usize::from(self.viewport.width).saturating_sub(strip_width) / 2
            }
            DockTabAlignment::Left => 0,
        }
    }
}

impl Strip {
    fn new(app: &App, area: Rect, group: usize, names: Option<&TabLabels>) -> Self {
        let mut strip = Self {
            items: Vec::new(),
            width: 0,
            prefix: crate::ui_desks::controls(app, area, group).width,
            new_button_width: 0,
        };
        // The new-tab button and scroll arrows stay put while tabs magnify.
        if app.dock_style_tabs && strip.available(area) > 3 {
            strip.new_button_width = 3;
        }
        let Some((tabs, active, _, _)) = group_state(app, group) else {
            return strip;
        };
        let owned_names;
        let names = if let Some(names) = names {
            names
        } else {
            owned_names = TabLabels::new(app, area, group, true);
            &owned_names
        };
        let mut counts = rustc_hash::FxHashMap::<u64, usize>::default();
        if !app.desks.membership.is_empty() {
            for tab in tabs {
                if let Some(named) = app.tab_group(tab) {
                    *counts.entry(named.id).or_default() += 1;
                }
            }
        }
        let mut last_group = None;
        for (index, tab) in tabs.iter().enumerate() {
            let named = app.tab_group(tab);
            if let Some(named) = named
                && last_group != Some(named.id)
            {
                let count = counts.get(&named.id).copied().unwrap_or(0);
                strip.push(
                    Kind::Group(named.id),
                    (named.name.width() + count.to_string().len() + 6).min(25),
                );
            }
            last_group = named.map(|g| g.id);
            if named.is_some_and(|g| g.collapsed) && index != active && !tab.pinned {
                continue;
            }
            let name = names.label(app, area, group, index, tab);
            let width = tab_label_width(app, tab, &name);
            strip.push(
                Kind::Tab {
                    index,
                    id: tab.editor.navigation_id,
                    full_width: names
                        .full_width(index)
                        .map_or(width, |full| width - name.width() + full),
                    min_width: width - name.width().saturating_sub(1),
                    closable: !tab.pinned,
                },
                width,
            );
        }
        if app.dock_style_tabs {
            strip.fit_tabs(area);
        } else {
            strip.push(Kind::New, 3);
        }
        strip
    }

    fn push(&mut self, kind: Kind, width: usize) {
        self.items.push(Item {
            kind,
            start: self.width,
            width,
        });
        self.width = self.width.saturating_add(width);
    }

    fn fit_tabs(&mut self, area: Rect) {
        let spare = self.available(area).saturating_sub(self.width);
        if spare == 0 {
            return;
        }
        let needed = |item: &Item| match item.kind {
            Kind::Tab { full_width, .. } => full_width
                .min(MAX_RESTING_TAB_WIDTH)
                .saturating_sub(item.width),
            _ => 0,
        };
        let needed_total: usize = self.items.iter().map(needed).sum();
        let budget = spare.min(needed_total);
        if budget == 0 {
            return;
        }
        let spend = |share: usize| {
            self.items
                .iter()
                .map(|item| needed(item).min(share))
                .sum::<usize>()
        };
        // Share columns evenly up to each tab's natural width and the cap.
        // Any room the titles don't use becomes space around the strip.
        let mut share = budget;
        if needed_total > spare {
            let mut first = 0;
            while first < share {
                let middle = first + (share - first).div_ceil(2);
                if spend(middle) <= spare {
                    first = middle;
                } else {
                    share = middle - 1;
                }
            }
        }
        let mut remainder = budget - spend(share);
        let mut start = 0;
        for item in &mut self.items {
            if matches!(item.kind, Kind::Tab { .. }) {
                let deficit = needed(item);
                item.width += deficit.min(share);
                if remainder > 0 && deficit > share {
                    item.width += 1;
                    remainder -= 1;
                }
            }
            item.start = start;
            start += item.width;
        }
        self.width = start;
    }

    fn available(&self, area: Rect) -> usize {
        usize::from(
            area.width
                .saturating_sub(self.prefix + self.new_button_width),
        )
    }

    fn max_scroll(&self, area: Rect) -> usize {
        let width = self.available(area);
        if width == 0 || self.width <= width {
            return 0;
        }
        self.width
            .saturating_sub(width.saturating_sub(2.min(width.saturating_sub(1))))
    }

    fn initial_scroll(&self, tab_offset: usize) -> usize {
        if tab_offset == 0 {
            return 0;
        }
        self.items
            .iter()
            .find(|item| matches!(item.kind, Kind::Tab { index, .. } if index >= tab_offset))
            .map_or(0, |item| item.start)
    }

    fn viewport(&self, area: Rect, columns: usize) -> (Rect, usize, usize) {
        let available = self.available(area);
        let left = if columns > 0 {
            2.min(available.saturating_sub(1))
        } else {
            0
        };
        let right = if columns.saturating_add(available.saturating_sub(left)) < self.width {
            2.min(available.saturating_sub(left + 1))
        } else {
            0
        };
        (
            Rect::new(
                area.x
                    .saturating_add(self.prefix)
                    .saturating_add(left as u16),
                area.y,
                available.saturating_sub(left + right) as u16,
                area.height,
            ),
            left,
            right,
        )
    }

    fn view(&self, app: &App, area: Rect, columns: usize) -> View {
        let columns = columns.min(self.max_scroll(area));
        let (viewport, left, right) = self.viewport(area, columns);
        View {
            area,
            viewport,
            desk: app.desks.active,
            geometry: if app.dock_style_tabs {
                rustc_hash::FxBuildHasher.hash_one(&self.items)
            } else {
                0
            },
            columns,
            left,
            right,
            alignment: if app.dock_style_tabs {
                app.dock_tab_alignment
            } else {
                DockTabAlignment::Left
            },
        }
    }
}

/// Move only the cells necessary to reveal the active label. In particular,
/// opening on the right keeps the tail of the previous tab at the left edge.
pub(crate) fn reveal(app: &mut App, area: Rect, group: usize) {
    let Some((tabs, active, tab_offset, previous)) = group_state(app, group) else {
        return;
    };
    let Some(tab) = tabs.get(active) else {
        return;
    };
    let anchor = tab.editor.navigation_id;
    let manual = if group == app.active_group {
        app.tab_scroll_manual_anchor == Some(active)
    } else {
        previous.is_some_and(|scroll| scroll.manual && scroll.anchor == anchor)
    };
    if manual {
        return;
    }
    let strip = Strip::new(app, area, group, None);
    if strip.available(area) == 0 {
        return;
    }
    let Some(target) = strip
        .items
        .iter()
        .find(|item| matches!(item.kind, Kind::Tab { index, .. } if index == active))
    else {
        return;
    };
    let max = strip.max_scroll(area);
    let mut columns = previous
        .map_or_else(|| strip.initial_scroll(tab_offset), |scroll| scroll.columns)
        .min(max);
    if target.start < columns
        || target.width > usize::from(strip.viewport(area, target.start).0.width)
    {
        columns = target.start.min(max);
    } else if target.start + target.width
        > columns + usize::from(strip.viewport(area, columns).0.width)
    {
        // From column one onward the right edge is monotonic, even when the
        // right arrow disappears. Find the first viewport containing the end.
        let mut first = columns.max(1);
        let mut last = max;
        while first < last {
            let middle = first + (last - first) / 2;
            if middle + usize::from(strip.viewport(area, middle).0.width)
                >= target.start + target.width
            {
                last = middle;
            } else {
                first = middle + 1;
            }
        }
        columns = first.min(max);
    }
    let offset = strip
        .items
        .iter()
        .find_map(|item| match item.kind {
            Kind::Tab { index, .. } if item.start + item.width > columns => Some(index),
            _ => None,
        })
        .unwrap_or(0);
    let scroll = Some(StripScroll {
        anchor,
        columns,
        manual: false,
    });
    if group == app.active_group {
        app.tab_strip_scroll = scroll;
        app.tab_scroll_offset = offset;
    } else if let Some(group) = app.groups.get_mut(group) {
        if group.tab_strip_scroll != scroll {
            group.inactive_chrome_cache = None;
        }
        group.tab_strip_scroll = scroll;
        group.tab_scroll_offset = offset;
    }
}

pub(crate) fn scroll_by(app: &mut App, area: Rect, group: usize, columns: isize) {
    let Some((tabs, active, tab_offset, _)) = group_state(app, group) else {
        return;
    };
    let Some(tab) = tabs.get(active) else {
        return;
    };
    let anchor = tab.editor.navigation_id;
    let strip = Strip::new(app, area, group, None);
    let max = strip.max_scroll(area);
    if app.dock_style_tabs && max == 0 {
        return;
    }
    let current = position(app, group)
        .map_or_else(|| strip.initial_scroll(tab_offset), |scroll| scroll.columns)
        .min(max);
    let scroll = StripScroll {
        anchor,
        columns: current.saturating_add_signed(columns).min(max),
        manual: true,
    };
    if group == app.active_group {
        app.tab_strip_scroll = Some(scroll);
        app.tab_scroll_manual_anchor = Some(app.active_tab);
    } else if let Some(group) = app.groups.get_mut(group) {
        group.tab_strip_scroll = Some(scroll);
        group.inactive_chrome_cache = None;
    }
}

pub(crate) fn max_tab_offset(app: &App, area: Rect, group: usize) -> usize {
    let strip = Strip::new(app, area, group, None);
    let columns = strip.max_scroll(area);
    strip
        .items
        .iter()
        .find_map(|item| match item.kind {
            Kind::Tab { index, .. } if item.start + item.width > columns => Some(index),
            _ => None,
        })
        .unwrap_or(0)
}

pub(super) fn hits(
    app: &App,
    area: Rect,
    group: usize,
    scroll: Option<StripScroll>,
    names: Option<&TabLabels>,
    now: Option<Instant>,
) -> TabBarHits {
    let strip = Strip::new(app, area, group, names);
    let columns = scroll.map_or_else(
        || strip.initial_scroll(group_state(app, group).map_or(0, |(_, _, offset, _)| offset)),
        |scroll| scroll.columns,
    );
    let view = strip.view(app, area, columns);
    if app.dock_style_tabs && !app.rendering_background_window {
        if let Some(now) = now {
            return dock::present(app, group, &strip, view, now);
        }
        let state = app.dock_tabs.borrow();
        return strip.project(view, state.painted(group, view));
    }
    strip.project(view, None)
}

impl Strip {
    fn project(&self, view: View, layout: Option<&dock::Layout>) -> TabBarHits {
        let View {
            area,
            viewport,
            columns,
            left,
            right,
            ..
        } = view;
        let empty = Rect::default();
        let mut hits = TabBarHits {
            tabs: Vec::new(),
            groups: Vec::new(),
            left: empty,
            right: empty,
            new_tab: empty,
            after_tabs: empty,
            tab_clips: Vec::new(),
            tab_widths: Vec::new(),
            dock_visuals: Vec::new(),
            group_clips: Vec::new(),
            new_tab_clip: 0,
        };
        if viewport.is_empty() {
            return hits;
        }
        hits.left = Rect::new(area.x.saturating_add(self.prefix), area.y, left as u16, 1);
        hits.right = Rect::new(viewport.right(), area.y, right as u16, 1);
        if self.new_button_width > 0 {
            hits.new_tab = Rect::new(
                area.right().saturating_sub(self.new_button_width),
                area.y,
                self.new_button_width,
                1,
            );
        }
        let clip = |start: i64, end: i64| {
            let first = start.max(i64::from(viewport.x));
            let end = end.min(i64::from(viewport.right()));
            if end <= first {
                return (empty, 0);
            }
            (
                Rect::new(first as u16, area.y, (end - first) as u16, 1),
                (first - start) as usize,
            )
        };
        let origin = i64::from(viewport.x) + view.inset(self.width) as i64 - columns as i64;
        // Using the same tie direction on both sides of zero keeps integer
        // tab widths intact when the centered strip moves half a column.
        let round_columns = |offset: f64| (offset + 0.5).floor() as i64;
        let mut extra = layout.map_or(0.0, |layout| layout.shift);
        let mut shift = round_columns(extra);
        for item in &self.items {
            let resting_start = origin + item.start as i64;
            let start = resting_start + shift;
            let motion = match (item.kind, layout) {
                (Kind::Tab { id, .. }, Some(layout)) => {
                    let motion = layout.tab(id);
                    extra += motion.width_change;
                    shift = round_columns(extra);
                    Some(motion)
                }
                _ => None,
            };
            let end = origin + (item.start + item.width) as i64 + shift;
            let width = (end - start) as usize;
            let (rect, inset) = clip(start, end);
            if rect.is_empty() {
                continue;
            }
            match item.kind {
                Kind::Tab {
                    index,
                    closable,
                    full_width,
                    ..
                } => {
                    let close = if closable {
                        CloseButton::trailing(width).rect(rect, inset)
                    } else {
                        empty
                    };
                    hits.tabs.push((index, rect, close));
                    hits.tab_clips.push(inset);
                    hits.tab_widths.push(width);
                    if let Some(motion) = motion {
                        // Keep the label at its resting column while it fits. Halving
                        // the rounded width makes it wobble as the edges step apart.
                        let left_growth = (resting_start - start).max(0) as usize;
                        hits.dock_visuals.push(DockTabVisual {
                            leading_padding: left_growth.min(width.saturating_sub(full_width)),
                            emphasis: motion.emphasis,
                        });
                    }
                }
                Kind::Group(id) => {
                    hits.groups.push((id, rect));
                    hits.group_clips.push((inset, item.width));
                }
                Kind::New => {
                    hits.new_tab = rect;
                    hits.new_tab_clip = inset;
                }
            }
        }
        if right == 0 {
            let end = self
                .items
                .last()
                .filter(|item| matches!(item.kind, Kind::New))
                .map_or(self.width, |item| item.start);
            let tail = origin + end as i64 + shift;
            let start = tail.clamp(i64::from(viewport.x), i64::from(viewport.right())) as u16;
            if start < area.right() {
                hits.after_tabs = Rect::new(start, area.y, area.right() - start, 1);
            }
        }
        hits
    }
}

#[cfg(test)]
#[path = "tab_strip_scroll_tests.rs"]
mod tests;
