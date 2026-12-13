//! A provider owns the graph. The host retains only bounded opaque steps
//! and UI restoration points. Only an explicit user gesture follows a link.
use super::*;

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Navigation {
    Push(String),
    Back(usize),
}

const MAX_DEPTH: usize = 64;

impl Navigation {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Push(t) => !t.is_empty() && t.len() <= 512 && !t.chars().any(char::is_control),
            Self::Back(n) => (1..=MAX_DEPTH).contains(n),
        }
    }
}

struct Step {
    view: usize,
    token: String,
    filter: String,
    selected: usize,
    scroll: usize,
    expanded: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Trail {
    steps: Vec<Step>,
    pub(super) anchor: Option<(usize, serde_json::Value)>,
    pub(super) pending: bool,
    pub(super) view_changed: bool,
    restore: Option<(usize, usize)>,
    viewports: std::collections::HashMap<usize, (usize, usize)>,
    pub(super) expanded: HashSet<String>,
    select_link: bool,
}
impl Trail {
    pub(super) fn anchor(idx: usize, params: &serde_json::Value) -> Self {
        Self {
            anchor: Some((idx, params.clone())),
            select_link: true,
            ..Default::default()
        }
    }
    pub(super) fn switch_view(
        &mut self,
        old: usize,
        new: usize,
        selected: usize,
        scroll: usize,
        id: &str,
    ) {
        self.viewports
            .insert(old, self.restore.take().unwrap_or((selected, scroll)));
        let position = self.viewports.remove(&new);
        self.select_link = position.is_none();
        if let Some((_, params)) = &mut self.anchor {
            params["view"] = json!(id);
        }
        self.view_changed = true;
        self.pending = true;
        self.restore = position;
    }

    pub(super) fn tokens(&self) -> serde_json::Value {
        json!(self.steps.iter().map(|s| &s.token).collect::<Vec<_>>())
    }
    pub(super) fn depth(&self) -> usize {
        self.steps.len()
    }
}

impl State {
    pub(super) fn can_navigate(&self, idx: usize) -> bool {
        idx < self.inspect.len() && self.trail.anchor.is_some()
    }

    pub(super) fn navigate(&mut self, nav: Navigation) {
        if self.trail.pending || self.requests != [None; 2] || self.trail.anchor.is_none() {
            return;
        }
        let depth = self.trail.depth();
        match nav {
            Navigation::Push(token) => {
                if depth >= MAX_DEPTH {
                    self.status = "Path limit · Ctrl+Home to restart".into();
                    return;
                }
                self.trail.viewports.clear();
                self.before_filter = None;
                self.filtering = false;
                self.trail.steps.push(Step {
                    view: self.current,
                    token,
                    filter: std::mem::take(&mut self.filter),
                    selected: self.selected,
                    scroll: self.scroll,
                    expanded: std::mem::take(&mut self.trail.expanded),
                });
                self.trail.select_link = true;
                self.selected = 0;
                self.scroll = 0;
            }
            Navigation::Back(n) if n > 0 && n <= depth => {
                let step = self.trail.steps.remove(depth - n);
                self.trail.steps.truncate(depth - n);
                self.trail.viewports.clear();
                self.before_filter = None;
                self.filtering = false;
                if self.current == step.view {
                    self.selected = step.selected;
                    self.scroll = step.scroll;
                    self.filter = step.filter;
                } else {
                    self.selected = 0;
                    self.scroll = 0;
                    self.trail
                        .viewports
                        .insert(step.view, (step.selected, step.scroll));
                    self.saved.entry(step.view).or_default().0 = step.filter;
                }
                self.trail.expanded = step.expanded;
            }
            _ => return,
        }
        self.trail.pending = true;
        self.status = "Following link…".into();
    }

    pub(super) fn branch_at(&self, idx: usize) -> Option<&str> {
        if !self.can_navigate(idx) {
            return None;
        }
        self.row(idx).branch.as_deref()
    }

    pub(super) fn toggle_branch(&mut self, idx: usize) {
        if self.trail.pending || self.requests != [None; 2] {
            return;
        }
        let Some(key) = self.branch_at(idx).map(str::to_owned) else {
            return;
        };
        if self.trail.expanded.remove(&key) {
            let depth = self.inspect[idx].depth;
            for child in &self.inspect[idx + 1..] {
                if child.depth <= depth {
                    break;
                }
                if let Some(key) = &child.branch {
                    self.trail.expanded.remove(key);
                }
            }
        } else if self.trail.expanded.len() >= 12 {
            self.status = "Collapse a branch to expand more".into();
            return;
        } else {
            self.trail.expanded.insert(key);
        }
        self.trail.pending = true;
        self.status = "Updating branches…".into();
    }

    pub(super) fn branch_key(&mut self, right: bool) -> bool {
        let Some(&idx) = self.visible.get(self.selected) else {
            return false;
        };
        let depth = self.row(idx).depth;
        if let Some(key) = self.branch_at(idx) {
            if self.trail.expanded.contains(key) != right {
                self.toggle_branch(idx);
                return true;
            }
            if right {
                if self
                    .visible
                    .get(self.selected + 1)
                    .is_some_and(|&j| self.row(j).depth > depth)
                {
                    self.selected += 1;
                    self.reveal();
                }
                return true;
            }
        }
        if !right
            && depth > 0
            && let Some(pos) = self.visible[..self.selected]
                .iter()
                .rposition(|&j| self.row(j).depth < depth)
        {
            self.selected = pos;
            self.reveal();
            return true;
        }
        false
    }

    pub(super) fn receive(
        &mut self,
        replies: &mut std::collections::HashMap<String, (i64, Vec<Row>)>,
        editor: bool,
    ) -> bool {
        let state = self;
        let mut redraw = false;
        for (i, key) in ["vtcode/sidebar", "vtcode/inspect"].into_iter().enumerate() {
            if let Some((id, rows)) = replies.remove(key)
                && state.requests[i] == Some(id)
            {
                state.requests[i] = None;
                if i == 0 {
                    state.outline = rows;
                    state.status.clear();
                } else {
                    if !rows.is_empty()
                        && rows != state.inspect
                        && state.scroll > 0
                        && editor
                        && state.status.is_empty()
                    {
                        state.scroll = 0;
                        state.selected = 0;
                    }
                    state.inspect = rows;
                    if state.requests[0].is_none() {
                        state.status.clear();
                    }
                }
                if i == 1
                    && let Some((selected, scroll)) = state.trail.restore.take()
                {
                    state.selected = selected;
                    state.scroll = scroll;
                }
                state.rebuild();
                if i == 1
                    && std::mem::take(&mut state.trail.select_link)
                    && state.trail.anchor.is_some()
                    && let Some(pos) = state
                        .visible
                        .iter()
                        .position(|&j| matches!(state.row(j).navigation, Some(Navigation::Push(_))))
                {
                    state.selected = pos;
                    state.scroll = 0;
                }
                if i == 1 && !editor && state.height > 0 {
                    state.reveal();
                }
                redraw = true;
            }
        }
        redraw
    }
}

// Previewing a graph location must not retarget the graph at that file.
pub(super) fn open_source(app: &mut App, loc: &lsp_types::Location) {
    let keep = app.custom_sidebar.trail.depth() > 0
        || app
            .custom_sidebar
            .inspect
            .iter()
            .any(|r| r.navigation.is_some());
    if !jump(app, loc) {
        app.notify_error("Could not open this source location in the current workspace");
    } else if !app.custom_sidebar.file_browser() && (keep || app.custom_sidebar.source_first()) {
        app.custom_sidebar.pinned = true;
    }
}
