use crate::app::App;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Filter {
    Include,
    Exclude,
}

impl Filter {
    pub(crate) const ALL: [Self; 2] = [Self::Include, Self::Exclude];

    pub(crate) fn path_field(self) -> u8 {
        2 + self as u8
    }

    pub(crate) fn extension_field(self) -> u8 {
        4 + self as u8
    }

    pub(crate) fn split(self, app: &App) -> bool {
        app.search_extensions[self as usize].is_some()
    }
}

impl App {
    pub(crate) fn toggle_search_filter(&mut self, filter: Filter) {
        let paths = match filter {
            Filter::Include => &mut self.search_include_pattern,
            Filter::Exclude => &mut self.search_exclude_pattern,
        };
        let extensions = &mut self.search_extensions[filter as usize];
        let before = crate::search_paths::combined_filter(paths, extensions.as_deref());
        if extensions.is_some() {
            *paths = before;
            *extensions = None;
        } else {
            let (path_text, extension_text) = crate::search_paths::split_filter(paths);
            *paths = path_text;
            *extensions = Some(extension_text);
            if before != crate::search_paths::combined_filter(paths, extensions.as_deref()) {
                self.schedule_global_search();
            }
        }
        let path = filter.path_field();
        let ext = filter.extension_field();
        for field in [path, ext] {
            self.global_search_field_cursors[field as usize] =
                self.global_search_field_text(field).len();
            self.global_search_field_selection_anchors[field as usize] = None;
            self.global_search_field_history_mut(field).edited();
        }
        self.search_focus_field = if filter.split(self) { ext } else { path };
        self.ensure_global_search_selection_visible();
    }

    pub(crate) fn global_search_fields(&self) -> impl DoubleEndedIterator<Item = u8> {
        [0, 1, 2, 4, 3, 5].into_iter().filter(|&field| match field {
            1 => self.global_search_replace_visible,
            4 => Filter::Include.split(self),
            5 => Filter::Exclude.split(self),
            _ => true,
        })
    }

    pub(crate) fn global_search_field_text(&self, field: u8) -> &str {
        match field {
            0 => &self.global_search_query,
            1 => &self.global_search_replace_query,
            2 => &self.search_include_pattern,
            3 => &self.search_exclude_pattern,
            4 | 5 => self.search_extensions[(field - 4) as usize]
                .as_deref()
                .unwrap_or_default(),
            _ => "",
        }
    }

    pub(crate) fn reset_global_search_cursors(&mut self) {
        self.global_search_field_cursors =
            std::array::from_fn(|i| self.global_search_field_text(i as u8).len());
        self.global_search_field_selection_anchors.fill(None);
        if !self
            .global_search_fields()
            .any(|field| field == self.search_focus_field)
        {
            self.search_focus_field = 0;
        }
    }

    pub(crate) fn file_search_visible(&self) -> bool {
        self.search_active
            && !self
                .tabs
                .get(self.active_tab)
                .is_some_and(|tab| tab.kind == crate::app::TabKind::Terminal)
    }

    pub(crate) fn restore_search_histories(&mut self, session: &crate::session::Session) {
        self.search_history = crate::search_history::History::restore(&session.search_history);
        self.global_search_history =
            crate::search_history::History::restore(&session.global_search_history);
        // Older sessions only retained the current workspace query.
        if session.global_search_history.is_empty() {
            self.global_search_history
                .record(&session.global_search_query);
        }
        for (field, entries, current) in [
            (
                1,
                &session.global_search_replace_history,
                session.global_search_replace_query.as_str(),
            ),
            (
                2,
                &session.search_include_history,
                session.search_include_pattern.as_str(),
            ),
            (
                3,
                &session.search_exclude_history,
                session.search_exclude_pattern.as_str(),
            ),
            (
                4,
                &session.search_extension_history[0],
                session.search_extensions[0].as_deref().unwrap_or_default(),
            ),
            (
                5,
                &session.search_extension_history[1],
                session.search_extensions[1].as_deref().unwrap_or_default(),
            ),
        ] {
            let history = self.global_search_field_history_mut(field);
            *history = crate::search_history::History::restore(entries);
            if entries.is_empty() {
                history.record(current);
            }
        }
        self.search_query.clear();
        self.search_cursor = 0;
        self.search_selection_anchor = None;
    }

    pub(crate) fn push_global_search_history(&mut self) {
        for field in 0..6 {
            let value = self.global_search_field_text(field).to_owned();
            self.global_search_field_history_mut(field).record(&value);
        }
    }

    pub(crate) fn global_search_field_history_mut(
        &mut self,
        field: u8,
    ) -> &mut crate::search_history::History {
        match field {
            0 => &mut self.global_search_history,
            1 => &mut self.global_search_replace_history,
            2 => &mut self.search_include_history,
            3 => &mut self.search_exclude_history,
            4 | 5 => &mut self.search_extension_history[(field - 4) as usize],
            _ => unreachable!("invalid workspace search field"),
        }
    }

    pub(crate) fn global_search_history_prev(&mut self) {
        let field = self.search_focus_field;
        let current = self.global_search_field_state_mut(field).0.clone();
        if let Some(value) = self
            .global_search_field_history_mut(field)
            .previous(&current)
        {
            self.apply_global_search_history_field(field, value);
        }
    }

    pub(crate) fn global_search_history_next(&mut self) {
        let field = self.search_focus_field;
        if let Some(value) = self.global_search_field_history_mut(field).next() {
            self.apply_global_search_history_field(field, value);
        }
    }

    fn apply_global_search_history_field(&mut self, field: u8, value: String) {
        let (text, cursor, anchor) = self.global_search_field_state_mut(field);
        *text = value;
        *cursor = text.len();
        *anchor = None;
        if field != 1 {
            self.schedule_global_search();
        }
    }

    pub(crate) fn global_search_field_state_mut(
        &mut self,
        field: u8,
    ) -> (&mut String, &mut usize, &mut Option<usize>) {
        let text = match field {
            0 => &mut self.global_search_query,
            1 => &mut self.global_search_replace_query,
            2 => &mut self.search_include_pattern,
            3 => &mut self.search_exclude_pattern,
            4 | 5 => self.search_extensions[(field - 4) as usize].get_or_insert_default(),
            _ => unreachable!("invalid workspace search field"),
        };
        (
            text,
            &mut self.global_search_field_cursors[field as usize],
            &mut self.global_search_field_selection_anchors[field as usize],
        )
    }

    pub(crate) fn global_search_set_field_cursor_char_index(
        &mut self,
        field: u8,
        target_char: usize,
    ) {
        let (text, cursor, selection_anchor) = self.global_search_field_state_mut(field);
        let mut byte_idx = text.len();
        for (i, (byte_idx_candidate, _)) in text.char_indices().enumerate() {
            if i == target_char {
                byte_idx = byte_idx_candidate;
                break;
            }
        }
        *cursor = byte_idx;
        *selection_anchor = None;
        Self::normalize_inline_cursor(text, cursor, selection_anchor);
    }
}
