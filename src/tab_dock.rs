use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::{Position, Rect},
};
use rustc_hash::FxHashMap;

use super::{App, Item, Kind, Strip, TabBarHits, View};
use crate::settings::DockTabAlignment;
use crate::ui_chrome_tabs::{TabEmphasis, close_button, indicator_blend, tab_bar_at};

const EXPAND: Duration = Duration::from_millis(170);
const COLLAPSE: Duration = Duration::from_millis(195);
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const NEIGHBOR_PEEK: usize = 3;
const NEIGHBOR_GLOW: [f32; 2] = [0.18, 0.07];

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct TabMotion {
    pub(super) width_change: f64,
    pub(super) emphasis: TabEmphasis,
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Layout {
    pub(super) shift: f64,
    tabs: FxHashMap<u64, TabMotion>,
}

impl Layout {
    pub(super) fn tab(&self, id: u64) -> TabMotion {
        self.tabs.get(&id).copied().unwrap_or_default()
    }

    fn resting(&self) -> bool {
        self.shift == 0.0 && self.tabs.is_empty()
    }

    fn set_width(&mut self, item: &Item, width: usize) {
        if let Kind::Tab { id, .. } = item.kind
            && width != item.width
        {
            self.tabs.entry(id).or_default().width_change = width as f64 - item.width as f64;
        }
    }

    fn emphasize(&mut self, focus: u64, before: &[Item], after: &[Item]) {
        self.tabs.entry(focus).or_default().emphasis.depth = 1.0;
        let preceding = before.iter().rev().filter_map(tab_id).zip(NEIGHBOR_GLOW);
        let following = after.iter().filter_map(tab_id).zip(NEIGHBOR_GLOW);
        for (id, tint) in preceding.chain(following) {
            self.tabs.entry(id).or_default().emphasis.nearby = tint;
        }
    }

    fn clear_emphasis(&mut self) {
        self.tabs.retain(|_, motion| {
            motion.emphasis = TabEmphasis::default();
            motion.width_change != 0.0
        });
    }

    fn interpolate(&self, to: &Self, amount: f64) -> Self {
        let mix = |from: f64, to: f64| from + (to - from) * amount;
        let fade = |from: f32, to: f32| from + (to - from) * amount as f32;
        let mut tabs = FxHashMap::default();
        // Retain fractional cells across retargets so the two ends of the
        // strip move together as each tab resizes.
        for &id in self.tabs.keys().chain(to.tabs.keys()) {
            let from = self.tab(id);
            let to = to.tab(id);
            let motion = TabMotion {
                width_change: mix(from.width_change, to.width_change),
                emphasis: TabEmphasis {
                    depth: fade(from.emphasis.depth, to.emphasis.depth),
                    nearby: fade(from.emphasis.nearby, to.emphasis.nearby),
                },
            };
            if motion != TabMotion::default() {
                tabs.insert(id, motion);
            }
        }
        Self {
            shift: mix(self.shift, to.shift),
            tabs,
        }
    }
}

struct Transition {
    from: Layout,
    to: Layout,
    start: Instant,
    duration: Duration,
    next_frame: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pointer {
    Outside,
    Over(u16),
    Pressed,
}

struct Pane {
    view: View,
    visible: bool,
    pointer: Pointer,
    painted: Layout,
    drops: Vec<(Rect, f32)>,
    transition: Option<Transition>,
}

impl Pane {
    fn new(view: View) -> Self {
        Self {
            view,
            visible: false,
            pointer: Pointer::Outside,
            painted: Layout::default(),
            drops: Vec::new(),
            transition: None,
        }
    }

    fn magnified(&self) -> bool {
        self.transition.is_some() || !self.painted.resting()
    }

    fn animate(&mut self, to: Layout, now: Instant) {
        if self
            .transition
            .as_ref()
            .is_some_and(|motion| motion.to == to)
        {
            return;
        }
        let duration = if to.tabs.values().any(|tab| tab.emphasis.depth > 0.0) {
            EXPAND
        } else {
            COLLAPSE
        };
        self.transition = (self.painted != to).then(|| Transition {
            from: self.painted.clone(),
            to,
            start: now,
            duration,
            next_frame: now,
        });
    }

    fn sample(&mut self, now: Instant) {
        let Some(motion) = &mut self.transition else {
            return;
        };
        let elapsed = now.saturating_duration_since(motion.start);
        if elapsed >= motion.duration {
            self.painted = self.transition.take().unwrap().to;
            return;
        }
        let t = elapsed.as_secs_f64() / motion.duration.as_secs_f64();
        self.painted = motion.from.interpolate(&motion.to, 1.0 - (1.0 - t).powi(3));
        motion.next_frame = (now + FRAME_INTERVAL).min(motion.start + motion.duration);
    }
}

#[derive(Default)]
pub(crate) struct State {
    panes: FxHashMap<usize, Pane>,
    pub(crate) tooltip_title_fits: bool,
}

impl State {
    pub(crate) fn clear(&mut self) {
        self.panes.clear();
        self.tooltip_title_fits = false;
    }

    pub(crate) fn begin_frame(&mut self) {
        self.panes.retain(|_, pane| pane.visible);
        for pane in self.panes.values_mut() {
            pane.visible = false;
        }
    }

    pub(super) fn painted(&self, group: usize, view: View) -> Option<&Layout> {
        self.panes
            .get(&group)
            .filter(|pane| pane.view == view)
            .map(|pane| &pane.painted)
    }

    pub(in crate::ui_chrome_tabs) fn magnified(&self, group: usize, area: Rect, desk: u64) -> bool {
        self.panes.get(&group).is_some_and(|pane| {
            pane.view.area == area && pane.view.desk == desk && pane.magnified()
        })
    }
}

fn pointer(app: &App) -> Option<Position> {
    (app.mouse_position_known
        && app.terminal_has_focus
        && !app.change_dir_active
        && !app.menu_active
        && !app.tab_context_active
        && !app.context_menu_active
        && !app.explorer_context_active
        && !app.settings_dropdown_open
        && app.desks.popup.mode.is_none()
        && app.text_input_context_menu.is_none()
        && crate::ui_modal::active(app).is_none()
        && crate::ui_quick_picker::active(app).is_none())
    .then_some(Position::new(app.mouse_col, app.mouse_row))
}

pub(crate) fn changes_chrome(app: &App, group: usize, area: Rect) -> bool {
    app.dock_style_tabs
        && !app.rendering_background_window
        && (app
            .dock_tabs
            .borrow()
            .magnified(group, area, app.desks.active)
            || pointer(app).is_some_and(|point| area.contains(point)))
}

pub(crate) fn next_wait(app: &App, now: Instant) -> Option<Duration> {
    if !app.dock_style_tabs || !app.terminal_has_focus {
        return None;
    }
    app.dock_tabs
        .borrow()
        .panes
        .iter()
        .filter_map(|(&group, pane)| {
            let motion = pane.transition.as_ref()?;
            let area = pane.view.area;
            (pane.visible
                && pane.view.desk == app.desks.active
                && tab_bar_at(app, Position::new(area.x, area.y)) == Some((group, area)))
            .then(|| motion.next_frame.saturating_duration_since(now))
        })
        .min()
}

pub(super) fn present(
    app: &App,
    group: usize,
    strip: &Strip,
    view: View,
    now: Instant,
) -> TabBarHits {
    let mut dock = app.dock_tabs.borrow_mut();
    if !app.terminal_has_focus || view.viewport.is_empty() {
        dock.panes.remove(&group);
        return strip.project(view, None);
    }
    let column = pointer(app)
        .filter(|point| view.viewport.contains(*point))
        .map(|point| point.x);
    if column.is_none() && !dock.panes.contains_key(&group) {
        return strip.project(view, None);
    }
    let pane = dock.panes.entry(group).or_insert_with(|| Pane::new(view));
    if pane.view != view {
        *pane = Pane::new(view);
    }
    pane.visible = true;
    let position = column.map_or(Pointer::Outside, Pointer::Over);
    if app.dragging_tab.is_some() {
        // Keep the cell the user pressed and let reorder hits use the same widths.
        pane.transition = None;
        pane.painted.clear_emphasis();
        pane.pointer = Pointer::Pressed;
    } else if position != pane.pointer {
        let hits = strip.project(view, Some(&pane.painted));
        pane.pointer = position;
        match column.and_then(|column| hits.tab_at(column).map(|hit| (column, hit))) {
            Some((column, (_, _, close))) if TabBarHits::contains(close, column) => {
                // A close button under the pointer must stay where it was drawn.
                let mut to = pane.painted.clone();
                to.clear_emphasis();
                pane.animate(to, now);
            }
            Some((column, (index, _, _))) => {
                let item_index = strip
                    .items
                    .iter()
                    .position(|item| matches!(item.kind, Kind::Tab { index: i, .. } if i == index))
                    .unwrap();
                pane.animate(goal(strip, view, item_index, column), now);
            }
            None => pane.animate(Layout::default(), now),
        }
    }
    pane.sample(now);
    let hits = strip.project(view, Some(&pane.painted));
    pane.drops.clear();
    pane.drops
        .extend(
            hits.tabs
                .iter()
                .zip(&hits.dock_visuals)
                .filter_map(|(&(_, rect, _), visual)| {
                    let depth = visual.emphasis.depth;
                    (depth > 0.08).then_some((rect, depth))
                }),
        );
    if pane.pointer == Pointer::Outside && !pane.magnified() {
        dock.panes.remove(&group);
    }
    hits
}

pub(crate) fn draw_breadcrumb_drop(
    f: &mut Frame,
    app: &App,
    group: usize,
    row: Rect,
    text_width: usize,
) {
    if !app.dock_style_tabs || app.rendering_background_window {
        return;
    }
    let text_end = row
        .x
        .saturating_add(text_width.min(usize::from(row.width)) as u16);
    let row = row.intersection(f.area());
    if row.is_empty() {
        return;
    }
    let dock = app.dock_tabs.borrow();
    let Some(pane) = dock.panes.get(&group).filter(|pane| {
        pane.visible && pane.view.desk == app.desks.active && pane.view.area.bottom() == row.y
    }) else {
        return;
    };
    let buffer = f.buffer_mut();
    for &(tab, depth) in &pane.drops {
        let center = tab.x + tab.width / 2;
        // Extend just the center of the tab. A short taper at either end
        // softens the transition from a thin edge to a half-cell drop.
        let half = (tab.width / 2).saturating_sub(1);
        let left = center - half;
        let right = center + half;
        let span = left.max(row.x)..right.min(row.right());
        // Use one continuous wash when the drop crosses the path. This
        // also covers spaces and the trailing cells of wide graphemes.
        let over_text = span.start < text_end;
        for x in span {
            let edge = (x - left + 1).min(right - x).min(3);
            let depth = depth * f32::from(edge) / 3.0;
            let Some(face) = buffer.cell((x, tab.y)).map(|cell| cell.bg) else {
                continue;
            };
            if let Some(cell) = buffer.cell_mut((x, row.y)) {
                let tint = indicator_blend(face, app.colors.fg_accent, 0.24);
                if over_text {
                    let bg = indicator_blend(cell.bg, tint, depth * 0.36);
                    cell.set_bg(bg);
                    if !cell.symbol().trim().is_empty() {
                        cell.set_fg(app.colors.ui.readable_foreground(cell.fg, bg, 4.5));
                    }
                } else if cell.symbol() == " " {
                    let color = indicator_blend(cell.bg, tint, depth * 0.72);
                    cell.set_symbol(if depth >= 0.62 { "▀" } else { "▔" });
                    cell.set_fg(color);
                }
            }
        }
    }
}

fn tab_id(item: &Item) -> Option<u64> {
    match item.kind {
        Kind::Tab { id, .. } => Some(id),
        _ => None,
    }
}

fn is_tab(item: &Item) -> bool {
    tab_id(item).is_some()
}

fn title_width(item: &Item) -> usize {
    match item.kind {
        Kind::Tab { full_width, .. } => full_width,
        _ => item.width,
    }
}

fn minimum_width(item: &Item, preserve_titles: bool) -> usize {
    match item.kind {
        Kind::Tab { min_width, .. } if !preserve_titles => min_width,
        _ => title_width(item).min(item.width),
    }
}

fn goal(strip: &Strip, view: View, position: usize, column: u16) -> Layout {
    let (before, tail) = strip.items.split_at(position);
    let (focus, after) = tail.split_first().unwrap();
    let Kind::Tab { id, closable, .. } = focus.kind else {
        unreachable!()
    };
    let column = usize::from(column - view.viewport.x);
    let available = usize::from(view.viewport.width);
    let close = if closable { close_button::WIDTH } else { 0 };
    let mut layout = Layout::default();
    layout.emphasize(id, before, after);
    let desired = title_width(focus).max(focus.width);
    let left_rest = focus.start;
    let right_rest = strip.width - focus.start - focus.width;
    if strip.width <= available {
        // A readable title can still magnify into the unused side margins.
        let desired = if desired == focus.width {
            let growth = focus.width.div_ceil(4).clamp(4, 8);
            desired + growth.min(available - strip.width)
        } else {
            desired
        };
        let preserve_titles = strip
            .items
            .iter()
            .all(|item| title_width(item) <= item.width);
        // A left-aligned strip has no leading margin. Let the tabs before
        // the pointer compact to make room for the expanding left edge.
        let preserve_left = preserve_titles
            && (view.alignment == DockTabAlignment::Center || strip.width == available);
        let left_min: usize = before
            .iter()
            .map(|item| minimum_width(item, preserve_left))
            .sum();
        let right_min: usize = after
            .iter()
            .map(|item| minimum_width(item, preserve_titles))
            .sum();
        let expanded = left_rest + desired + right_rest;
        // Limit the margins so a fast sweep keeps the pointer on the tab body.
        let spare = match view.alignment {
            DockTabAlignment::Center => available
                .saturating_sub(expanded)
                .min(2 * column.saturating_sub(left_min) + 1)
                .min(2 * available.saturating_sub(column + 1 + close + right_min)),
            DockTabAlignment::Left => {
                // Only the right half of the growth needs trailing space.
                // Near the first tab, send any shortfall to the right too.
                let from_left = ((desired - focus.width) / 2).min(left_rest - left_min);
                available
                    .saturating_sub((expanded - from_left).max(column + 1 + close + right_rest))
            }
        };
        let available = available - spare;
        let inset = view.inset(available);
        let resting_inset = view.inset(strip.width);
        let column = column - inset;
        // Neither side gets wider than it was at rest. The focused tab can
        // take a few more cells when the previous hover left it under the cursor.
        let left_limit = left_rest.min(column);
        let right_limit = right_rest.min(available - column - close - 1);
        let width = desired.clamp(
            available - left_limit - right_limit,
            available - left_min - right_min,
        );
        let side_space = available - width;
        let earliest = left_min.max(side_space.saturating_sub(right_limit));
        let latest = left_limit.min(side_space - right_min);
        let left = (resting_inset + focus.start)
            .saturating_sub(inset + (width - focus.width) / 2)
            .clamp(earliest, latest);
        layout.shift = (inset as i64 - resting_inset as i64) as f64;
        resize_side(before.iter().rev(), left, preserve_left, &mut layout);
        layout.set_width(focus, width);
        resize_side(
            after.iter(),
            side_space - left,
            preserve_titles,
            &mut layout,
        );
        return layout;
    }

    // For scrolling strips, a bounded translation makes space for a clipped
    // title. The start and end still cover the viewport throughout the motion.
    let peek_left = usize::from(before.iter().any(is_tab)) * NEIGHBOR_PEEK;
    let peek_right = usize::from(after.iter().any(is_tab)) * NEIGHBOR_PEEK;
    let available = available as i64;
    let column = column as i64;
    let width = desired
        .min((available as usize).saturating_sub(peek_left + peek_right))
        .max(focus.width) as i64;
    let width = width
        .max(column + 1 + close as i64 - left_rest as i64)
        .max(available - right_rest as i64 - column);
    let earliest = (available - right_rest as i64 - width).max(column + 1 + close as i64 - width);
    let latest = (left_rest as i64).min(column);
    let preferred_left = (peek_left as i64).min(column);
    let preferred_right = (available - peek_right as i64 - width).max(preferred_left);
    let resting_left = focus.start as i64 - view.columns as i64;
    let centered = resting_left - (width - focus.width as i64) / 2;
    let left = centered
        .clamp(preferred_left, preferred_right)
        .clamp(earliest, latest);
    layout.shift = (left - left_rest as i64 + view.columns as i64) as f64;
    layout.set_width(focus, width as usize);
    layout
}

fn resize_side<'a>(
    items: impl Iterator<Item = &'a Item>,
    budget: usize,
    preserve_titles: bool,
    layout: &mut Layout,
) {
    let mut total = 0;
    let mut tabs = Vec::new();
    for item in items {
        if is_tab(item) {
            tabs.push((item, item.width));
        }
        total += item.width;
    }
    let mut excess = total.saturating_sub(budget);
    if excess == 0 {
        return;
    }
    // Take existing padding first. Then shorten tabs from the outside in,
    // keeping titles closest to the pointer as readable as possible.
    for (item, width) in tabs.iter_mut().rev() {
        let floor = title_width(item).max(minimum_width(item, preserve_titles));
        let padding = item.width.saturating_sub(floor);
        let take = excess.min(padding);
        *width -= take;
        excess -= take;
    }
    for (item, width) in tabs.iter_mut().rev() {
        let take = excess.min(*width - minimum_width(item, preserve_titles));
        *width -= take;
        excess -= take;
    }
    for (item, width) in tabs {
        layout.set_width(item, width);
    }
}
