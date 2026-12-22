//! Settings UI display methods.
//!
//! Contains settings metadata (categories, field kinds, descriptions),
//! text wrapping, and settings list filtering/scrolling.
//! Extracted from `app_session.rs`.

use crate::animation_config::{AnimationEffect, AnimationSettings};
use crate::app::{App, AutoSaveMode};

pub(crate) const SETTINGS_CATEGORIES: &[&str] = &[
    "Commonly Used",
    "Text Editor",
    "Workbench",
    "Features",
    "Files",
    "Keyboard Shortcuts",
    "Agent Chat",
    "Animations",
    "Language Servers",
    "Source Control",
    "Autocomplete",
    "All",
];

pub(crate) const SETTINGS_ANIMATIONS_CATEGORY: usize = 7;
pub(crate) const SETTINGS_AUTOCOMPLETE_CATEGORY: usize = 10;
pub(crate) const SETTINGS_ALL_CATEGORY: usize = SETTINGS_CATEGORIES.len() - 1;

// Display order only. Saved shortcuts refer to the original binding indices,
// and one command can have several bindings with different labels or handlers.
pub(crate) const SHORTCUT_GROUPS: &[(&str, &[&str])] = &[
    (
        "File",
        &[
            "save",
            "save_as",
            "save_all",
            "new_file",
            "switch_header_source",
            "quit",
        ],
    ),
    (
        "Tabs",
        &[
            "close_tab",
            "reopen_closed",
            "tab_close_saved",
            "tab_close_all",
            "close_group_tabs",
            "tab_group_add",
            "next_tab",
            "next_tab_page",
            "prev_tab",
            "prev_tab_page",
            "move_tab_left",
            "move_tab_right",
            "goto_tab_1",
            "goto_tab_2",
            "goto_tab_3",
            "goto_tab_4",
            "goto_tab_5",
            "goto_tab_6",
            "goto_tab_7",
            "goto_tab_8",
            "goto_tab_9",
        ],
    ),
    (
        "Editor",
        &[
            "undo",
            "redo",
            "copy",
            "cut",
            "paste",
            "paste_plain",
            "clipboard_history",
            "insert_line_above",
            "insert_line_below",
            "duplicate_line_up",
            "duplicate_line",
            "move_line_up",
            "move_line_down",
            "delete_line",
            "delete_to_line_start",
            "delete_to_line_end",
            "join_lines",
            "indent_line",
            "outdent_line",
            "trim_trailing",
            "toggle_case",
            "toggle_comment",
            "toggle_block_comment",
            "add_line_comment",
            "remove_line_comment",
        ],
    ),
    (
        "Selection",
        &[
            "select_all",
            "select_line",
            "expand_selection",
            "shrink_selection",
            "select_to_bracket",
            "select_next_occurrence",
            "skip_occurrence",
            "select_all_occurrences",
            "add_cursor_above",
            "add_cursor_below",
            "add_cursors_line_ends",
            "cursor_undo",
        ],
    ),
    (
        "Code Assistance",
        &[
            "trigger_suggest",
            "trigger_parameter_hints",
            "vtcomplete_inline_request",
            "vtcomplete_inline_accept_word",
            "code_action",
            "rename_symbol",
            "format_document",
            "format_selection",
        ],
    ),
    (
        "Folding",
        &[
            "fold",
            "unfold",
            "fold_all",
            "unfold_all",
            "fold_level_1",
            "fold_level_2",
            "fold_level_3",
            "fold_level_4",
            "fold_level_5",
            "fold_level_6",
            "fold_level_7",
            "fold_level_8",
            "fold_level_9",
        ],
    ),
    ("Macros", &["macro_start", "macro_stop", "macro_replay"]),
    (
        "Search",
        &[
            "find",
            "find_replace",
            "find_next",
            "find_prev",
            "global_search",
            "global_replace",
        ],
    ),
    (
        "Navigation",
        &[
            "navigate_back",
            "navigate_forward",
            "goto_last_edit",
            "quick_open",
            "go_to_line",
            "goto_symbol",
            "goto_workspace_symbol",
            "go_to_definition",
            "go_to_implementation",
            "find_references",
            "goto_bracket",
            "paragraph_up",
            "paragraph_down",
            "next_diagnostic",
            "prev_diagnostic",
            "next_change",
            "prev_change",
            "toggle_bookmark",
            "prev_bookmark",
        ],
    ),
    (
        "View",
        &[
            "toggle_menu_bar",
            "toggle_word_wrap",
            "toggle_zen",
            "split_editor",
            "desk_switch",
            "toggle_problems",
            "markdown_preview",
            "acp_chat",
        ],
    ),
    (
        "File Explorer",
        &[
            "toggle_explorer",
            "show_explorer",
            "change_dir",
            "workspace_next",
            "workspace_previous",
        ],
    ),
    ("Source Control", &["source_control", "toggle_review_mode"]),
    ("Terminal", &["new_terminal", "toggle_terminal"]),
    ("Extensions", &["extensions"]),
    ("General", &["palette", "settings", "show_shortcuts"]),
];

/// Additional pages that show existing settings by ID.
pub(crate) const ADDITIONAL_SETTING_PLACEMENTS: &[(&str, usize, &str)] = &[(
    "minimap_overview",
    SETTINGS_ANIMATIONS_CATEGORY,
    "Navigation",
)];

const ANIMATION_SECTIONS: &[(&str, &str, &[AnimationEffect])] = &[
    (
        "Cursor",
        "heading_animation_cursor",
        &[AnimationEffect::CursorSmear, AnimationEffect::CursorFire],
    ),
    (
        "Editing",
        "heading_animation_editing",
        &[AnimationEffect::WhitespaceReveal],
    ),
    (
        "Code Structure",
        "heading_animation_structure",
        &[AnimationEffect::ScopeConnector],
    ),
    (
        "Navigation",
        "heading_animation_navigation",
        &[AnimationEffect::TabSlide],
    ),
    ("Startup & Exit", "heading_animation_screen", &[]),
    ("Shared Frame Rate", "heading_animation_timing", &[]),
];

impl App {
    pub(crate) fn settings_categories() -> &'static [&'static str] {
        SETTINGS_CATEGORIES
    }

    pub(crate) fn settings_category_for_id(setting_id: &str) -> usize {
        if crate::app_vtcomplete_settings::field(setting_id).is_some() {
            return SETTINGS_AUTOCOMPLETE_CATEGORY;
        }
        if setting_id.starts_with("animation_") || setting_id.starts_with("heading_animation") {
            return SETTINGS_ANIMATIONS_CATEGORY;
        }
        if setting_id.starts_with("kb_")
            || setting_id == "heading_shortcuts"
            || setting_id.starts_with("heading_kb_")
            || setting_id.starts_with("shortcut_ro_")
        {
            return 5;
        }
        match setting_id {
            "source_control_enabled" | "source_control_show_untracked" | "diff_algorithm" => 9,
            "lsp_servers" | "lsp_enabled" | "lsp_diagnostic_delay_ms" => 8,
            "acp_agents" => 6,
            "heading_autocomplete" | "quick_suggestions" => SETTINGS_AUTOCOMPLETE_CATEGORY,
            "heading_editor"
            | "tab_size"
            | "use_tabs"
            | "word_wrap"
            | "word_wrap_column"
            | "whitespace"
            | "comment_whitespace"
            | "read_only"
            | "vim_mode"
            | "vim_ctrl_keys"
            | "vim_system_clipboard"
            | "hover_enabled"
            | "format_on_type"
            | "format_on_save"
            | "formatters"
            | "cursor_style"
            | "cursor_blinking"
            | "cursor_surrounding_lines"
            | "minimap"
            | "minimap_overview"
            | "minimap_width" => 1,
            "heading_features"
            | "indent_rainbow"
            | "color_preview"
            | "bracket_pair_colorization"
            | "error_lens"
            | "inlay_hints"
            | "code_lens"
            | "semantic_highlighting"
            | "highlight_words_across_tabs"
            | "sticky_scroll"
            | "sticky_scroll_max"
            | "scroll_past_end"
            | "focus_mode"
            | "word_count"
            | "screencast_mode"
            | "rulers"
            | "heading_search"
            | "search_case_sensitive"
            | "search_whole_word"
            | "search_regex"
            | "global_search_case_sensitive"
            | "global_search_whole_word"
            | "global_search_regex"
            | "global_search_preserve_case"
            | "search_preserve_case"
            | "search_exclude"
            | "search_debounce_ms"
            | "max_global_search_results"
            | "scroll_speed" => 3,
            "files_exclude"
            | "heading_save"
            | "trim_trailing"
            | "final_newline"
            | "language_associations"
            | "large_file_confirmation_mb"
            | "large_file_threshold_mb"
            | "large_file_analysis_timeout_ms"
            | "heading_cursor"
            | "auto_save_mode"
            | "auto_save_delay" => 4,
            _ => 2,
        }
    }

    pub(crate) fn setting_field_kind(setting_id: &str) -> &'static str {
        if let Some(field) = crate::app_vtcomplete_settings::field(setting_id) {
            return field.2;
        }
        if setting_id == "animation_scope_bubble_languages" {
            return "action";
        }
        if AnimationSettings::effect_for_duration_id(setting_id).is_some()
            || AnimationSettings::effect_for_intensity_id(setting_id).is_some()
        {
            return "number";
        }
        if matches!(
            setting_id,
            "animation_scope_bubble_tight" | "animation_scope_bubble_fill"
        ) {
            return "checkbox";
        }
        if setting_id == "animation_scope_bubble_disabled_languages" {
            return "language-list";
        }
        if AnimationSettings::effect_for_id(setting_id).is_some() {
            return "checkbox";
        }
        if setting_id.starts_with("heading_") {
            return "heading";
        }
        if setting_id.starts_with("kb_") {
            return "shortcut";
        }
        match setting_id {
            "files_exclude" | "search_exclude" => "exclusions",
            "acp_agents" | "lsp_servers" | "formatters" | "language_associations" => "action",
            "animation_copy"
            | "animation_cursor_smear_when_typing"
            | "animation_startup"
            | "animation_exit" => "checkbox",
            "animation_copy_duration_ms"
            | "animation_startup_duration_ms"
            | "animation_exit_duration_ms"
            | "sidebar_auto_hide_animation_duration_ms" => "number",
            "lsp_enabled" | "source_control_enabled" | "source_control_show_untracked" => {
                "checkbox"
            }
            "animation_duration_ms" | "animation_fps" | "animation_intensity" => "number",
            "tab_size"
            | "minimap_width"
            | "compact_tab_name_width"
            | "panel_height"
            | "auto_save_delay"
            | "lsp_diagnostic_delay_ms"
            | "scroll_speed"
            | "word_wrap_column"
            | "sticky_scroll_max"
            | "max_global_search_results"
            | "search_debounce_ms"
            | "cursor_surrounding_lines"
            | "large_file_confirmation_mb"
            | "large_file_threshold_mb"
            | "large_file_analysis_timeout_ms" => "number",
            "theme"
            | "sidebar_pos"
            | "activity_bar_position"
            | "clock_position"
            | "dock_tab_alignment"
            | "update_mode"
            | "rulers"
            | "cursor_style"
            | "auto_save_mode"
            | "whitespace"
            | "comment_whitespace"
            | "diff_algorithm" => "dropdown",
            "use_tabs"
            | "word_wrap"
            | "read_only"
            | "quick_suggestions"
            | "hover_enabled"
            | "format_on_type"
            | "explorer"
            | "vim_mode"
            | "vim_ctrl_keys"
            | "vim_system_clipboard"
            | "show_open_editors"
            | "sidebar_auto_hide"
            | "sidebar_auto_hide_animation"
            | "minimap"
            | "minimap_overview"
            | "line_numbers"
            | "relative_lines"
            | "panel"
            | "zen"
            | "indent_rainbow"
            | "color_preview"
            | "bracket_pair_colorization"
            | "error_lens"
            | "sticky_scroll"
            | "focus_mode"
            | "word_count"
            | "trim_trailing"
            | "format_on_save"
            | "final_newline"
            | "scroll_past_end"
            | "indent_guides"
            | "activity_bar"
            | "breadcrumbs"
            | "status_bar"
            | "clock_show_date"
            | "tab_bar"
            | "dock_style_tabs"
            | "compact_tab_names"
            | "preview_tabs"
            | "mouse_back_forward"
            | "menu_bar"
            | "inlay_hints"
            | "code_lens"
            | "semantic_highlighting"
            | "highlight_words_across_tabs"
            | "screencast_mode"
            | "search_case_sensitive"
            | "search_whole_word"
            | "search_regex"
            | "search_preserve_case"
            | "global_search_case_sensitive"
            | "global_search_whole_word"
            | "global_search_regex"
            | "global_search_preserve_case"
            | "cursor_blinking" => "checkbox",
            _ => "text",
        }
    }

    /// Map Settings UI identifiers to their serialized `settings.json` keys.
    /// Keeping this mapping in one place ensures scope writes and reset/source
    /// indicators always address the same field.
    pub(crate) fn setting_json_key(setting_id: &str) -> Option<&'static str> {
        if let Some(effect) = AnimationSettings::effect_for_duration_id(setting_id) {
            return Some(effect.duration_json_key());
        }
        if let Some(effect) = AnimationSettings::effect_for_intensity_id(setting_id) {
            return Some(effect.intensity_json_key());
        }
        if let Some(effect) = AnimationSettings::effect_for_id(setting_id) {
            return Some(effect.json_key());
        }
        if setting_id.starts_with("kb_") {
            return Some("keybindings");
        }
        Some(match setting_id {
            "animation_copy" => "animationCopy",
            "animation_copy_duration_ms" => "animationCopyDurationMs",
            "animation_startup" => "animationStartup",
            "animation_startup_duration_ms" => "animationStartupDurationMs",
            "animation_exit" => "animationExit",
            "animation_exit_duration_ms" => "animationExitDurationMs",
            "animation_cursor_smear_when_typing" => "animationCursorSmearWhenTyping",
            "formatters" => "formatters",
            "language_associations" => "languageAssociations",
            "acp_agents" => "acpAgents",
            "lsp_servers" => "lspServers",
            "lsp_enabled" => "lspEnabled",
            "source_control_enabled" => "sourceControlEnabled",
            "source_control_show_untracked" => "sourceControlShowUntracked",
            "diff_algorithm" => "diffEditor.diffAlgorithm",
            "lsp_diagnostic_delay_ms" => "lspDiagnosticDelayMs",
            "animation_duration_ms" => "animationDurationMs",
            "animation_fps" => "animationFps",
            "animation_intensity" => "animationIntensity",
            "animation_scope_bubble_languages" => "animationScopeBubbleLanguages",
            "animation_scope_bubble_tight" => "animationScopeBubbleTight",
            "animation_scope_bubble_fill" => "animationScopeBubbleFill",
            "animation_scope_bubble_disabled_languages" => "animationScopeBubbleDisabledLanguages",
            "tab_size" => "tabSize",
            "use_tabs" => "useTabs",
            "word_wrap" => "wordWrap",
            "word_wrap_column" => "wordWrapColumn",
            "whitespace" => "whitespaceMode",
            "comment_whitespace" => "commentWhitespaceMode",
            "read_only" => "readOnly",
            "quick_suggestions" => "quickSuggestions",
            "hover_enabled" => "hoverEnabled",
            "vim_mode" => "vimMode",
            "vim_ctrl_keys" => "vimUseCtrlKeys",
            "vim_system_clipboard" => "vimUseSystemClipboard",
            "format_on_type" => "formatOnType",
            "theme" => "theme",
            "explorer" => "showExplorer",
            "sidebar_auto_hide" => "sidebarAutoHide",
            "sidebar_auto_hide_animation" => "sidebarAutoHideAnimation",
            "sidebar_auto_hide_animation_duration_ms" => "sidebarAutoHideAnimationDurationMs",
            "show_open_editors" => "showOpenEditors",
            "minimap" => "showMinimap",
            "minimap_width" => "minimapWidth",
            "minimap_overview" => "minimapOverview",
            "line_numbers" => "showLineNumbers",
            "relative_lines" => "relativeLineNumbers",
            "indent_guides" => "showIndentGuides",
            "activity_bar" => "showActivityBar",
            "activity_bar_position" => "activityBarPosition",
            "update_mode" => "update.mode",
            "breadcrumbs" => "showBreadcrumbs",
            "status_bar" => "showStatusBar",
            "clock_position" => "clockPosition",
            "clock_show_date" => "clockShowDate",
            "tab_bar" => "showTabBar",
            "dock_style_tabs" => "dockStyleTabs",
            "dock_tab_alignment" => "dockTabAlignment",
            "compact_tab_names" => "compactTabNames",
            "compact_tab_name_width" => "compactTabNameWidth",
            "preview_tabs" => "enablePreviewTabs",
            "mouse_back_forward" => "workbench.editor.mouseBackForwardToNavigate",
            "menu_bar" => "showMenuBar",
            "panel" => "showPanel",
            "panel_height" => "panelHeight",
            "sidebar_pos" => "sidebarRight",
            "zen" => "zenMode",
            "indent_rainbow" => "indentRainbow",
            "color_preview" => "colorPreview",
            "bracket_pair_colorization" => "bracketPairColorization",
            "highlight_words_across_tabs" => "highlightWordsAcrossTabs",
            "error_lens" => "errorLens",
            "inlay_hints" => "inlayHints",
            "code_lens" => "codeLens",
            "semantic_highlighting" => "semanticHighlighting",
            "sticky_scroll" => "stickyScroll",
            "sticky_scroll_max" => "stickyScrollMax",
            "scroll_past_end" => "scrollPastEnd",
            "focus_mode" => "focusMode",
            "word_count" => "showWordCount",
            "screencast_mode" => "screencastMode",
            "rulers" => "rulers",
            "search_case_sensitive" => "searchCaseSensitive",
            "search_whole_word" => "searchWholeWord",
            "search_regex" => "searchRegex",
            "search_preserve_case" => "searchPreserveCase",
            "global_search_case_sensitive" => "globalSearchCaseSensitive",
            "global_search_whole_word" => "globalSearchWholeWord",
            "global_search_regex" => "globalSearchRegex",
            "global_search_preserve_case" => "globalSearchPreserveCase",
            "search_debounce_ms" => "search.searchOnTypeDebouncePeriod",
            "files_exclude" => "files.exclude",
            "search_exclude" => "search.exclude",
            "max_global_search_results" => "maxGlobalSearchResults",
            "large_file_confirmation_mb" => "largeFileConfirmationMb",
            "large_file_threshold_mb" => "largeFileThresholdMb",
            "large_file_analysis_timeout_ms" => "largeFileAnalysisTimeoutMs",
            "trim_trailing" => "trimTrailingOnSave",
            "format_on_save" => "formatOnSave",
            "final_newline" => "insertFinalNewline",
            "cursor_style" => "cursorStyle",
            "cursor_blinking" => "cursorBlinking",
            "cursor_surrounding_lines" => "cursorSurroundingLines",
            "scroll_speed" => "scrollSpeed",
            "auto_save_mode" => "autoSave",
            "auto_save_delay" => "autoSaveDelay",
            _ => return None,
        })
    }

    pub(crate) fn setting_is_defined_in_layer(
        &self,
        setting_id: &str,
        settings: &crate::settings::Settings,
    ) -> bool {
        if crate::app_vtcomplete_settings::field(setting_id).is_some() {
            return self.completion_setting_modified(setting_id);
        }
        if setting_id == "word_count" && settings.status_bar_items.contains_key("word_count") {
            return true;
        }
        if let Some(index) = setting_id
            .strip_prefix("kb_")
            .and_then(|value| value.parse::<usize>().ok())
        {
            return settings.keybindings.as_ref().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    Self::shortcut_entry_index(&self.keybindings, entry) == Some(index)
                })
            });
        }
        let Some(key) = Self::setting_json_key(setting_id) else {
            return false;
        };
        serde_json::to_value(settings)
            .ok()
            .and_then(|value| value.get(key).cloned())
            .is_some_and(|value| !value.is_null())
    }

    pub(crate) fn setting_source_label(&self, setting_id: &str) -> &'static str {
        if crate::app_vtcomplete_settings::field(setting_id).is_some() {
            return if self.completion_setting_modified(setting_id) {
                "Project"
            } else {
                "Project default"
            };
        }
        if Self::setting_json_key(setting_id).is_none() {
            return "";
        }
        match self.settings_scope {
            crate::settings::SettingsScope::Global => {
                if self.setting_is_defined_in_layer(setting_id, &self.settings_global) {
                    crate::settings::SettingsScope::Global.label()
                } else {
                    "Default"
                }
            }
            crate::settings::SettingsScope::Workspace => {
                if self.setting_is_defined_in_layer(setting_id, &self.settings_workspace) {
                    crate::settings::SettingsScope::Workspace.label()
                } else if self.setting_is_defined_in_layer(setting_id, &self.settings_global) {
                    "Inherited · Global"
                } else {
                    "Inherited · Default"
                }
            }
        }
    }

    fn format_scoped_setting_value(
        &self,
        setting_id: &str,
        value: &serde_json::Value,
        fallback: &str,
    ) -> String {
        if matches!(setting_id, "files_exclude" | "search_exclude") {
            return value.to_string();
        }
        if setting_id == "animation_scope_bubble_languages" {
            return format!(
                " Configure… ({}) ",
                value.as_object().map_or(0, serde_json::Map::len)
            );
        }
        if setting_id == "acp_agents" {
            let count = value.as_array().map_or(0, Vec::len);
            return format!(" Manage Agents… ({count}) ");
        }
        if setting_id == "lsp_servers" {
            return format!(
                " Manage Servers… ({}) ",
                value.as_array().map_or(0, Vec::len)
            );
        }
        if setting_id == "language_associations" {
            return format!(
                " Manage Associations… ({}) ",
                value.as_object().map_or(0, serde_json::Map::len)
            );
        }
        if setting_id == "animation_scope_bubble_disabled_languages" {
            return value
                .as_array()
                .map(|languages| {
                    languages
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_else(|| fallback.to_owned());
        }
        if let Some(boolean) = value.as_bool() {
            return if boolean { "On" } else { "Off" }.to_string();
        }
        if value.is_number() {
            return value.to_string();
        }
        if setting_id == "rulers" {
            let Some(values) = value.as_array() else {
                return fallback.to_string();
            };
            if values.is_empty() {
                return "None".to_string();
            }
            return values
                .iter()
                .filter_map(serde_json::Value::as_u64)
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(", ");
        }
        let Some(text) = value.as_str() else {
            return fallback.to_string();
        };
        match setting_id {
            "clock_position" => {
                serde_json::from_value::<crate::settings::ClockPosition>(value.clone())
                    .unwrap_or_default()
                    .label()
                    .into()
            }
            "theme" => self
                .loaded_themes
                .iter()
                .find(|theme| theme.config_key == text)
                .map(|theme| theme.name.clone())
                .unwrap_or_else(|| text.to_string()),
            "whitespace"
            | "comment_whitespace"
            | "cursor_style"
            | "activity_bar_position"
            | "dock_tab_alignment"
            | "update_mode"
            | "diff_algorithm" => {
                let mut chars = text.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                    .unwrap_or_default()
            }
            "auto_save_mode" => match text {
                "afterDelay" => "After Delay".to_string(),
                "onFocusChange" => "On Focus Change".to_string(),
                "onWindowChange" => "On Window Change".to_string(),
                _ => "Off".to_string(),
            },
            _ => text.to_string(),
        }
    }

    pub(crate) fn keybindings_for_settings(
        settings: &crate::settings::Settings,
    ) -> Vec<crate::app::KeyBinding> {
        let mut bindings = crate::app::default_keybindings();
        let Some(overrides) = settings.keybindings.as_ref() else {
            return bindings;
        };
        Self::apply_shortcut_overrides(&mut bindings, overrides);
        bindings
    }

    pub(crate) fn setting_description(setting_id: &str) -> &'static str {
        if let Some(field) = crate::app_vtcomplete_settings::field(setting_id) {
            return field.3;
        }
        if setting_id == AnimationEffect::ScopeConnector.duration_id() {
            return "Duration of the scope outline animation in milliseconds (1–5000). When Background Fill is enabled, its animation follows the outline and uses the same duration.";
        }
        if AnimationSettings::effect_for_duration_id(setting_id).is_some() {
            return "Duration of this effect in milliseconds (1–5000). Other animation durations are independent.";
        }
        if AnimationSettings::effect_for_intensity_id(setting_id).is_some() {
            return "Strength of this effect, from subtle (5) to vivid (100). Other animation intensities are independent.";
        }
        if let Some(effect) = AnimationSettings::effect_for_id(setting_id) {
            return effect.description();
        }
        if setting_id.starts_with("kb_") {
            return "";
        }
        if setting_id.starts_with("shortcut_ro_") {
            return "";
        }
        match setting_id {
            "files_exclude" => {
                "Configure glob patterns for files and folders to hide in Explorer. Search inherits these patterns. Settings patterns are relative to the open folder's root."
            }
            "search_exclude" => {
                "Configure glob patterns to exclude from folder text search and Quick Open. Inherits all patterns from Files: Exclude. Disable a pattern here to override an inherited exclusion."
            }
            "acp_agents" => {
                "Add, edit, or remove local ACP agents. Configure names, executables, arguments, environment variables, and request timeouts with a form."
            }
            "lsp_servers" => {
                "Set up language servers (LSP) for completion, diagnostics, navigation, and formatting. Add an executable, language ID, file patterns, arguments, and initialization options. Install the server separately. Saved servers override extension defaults for the same language."
            }
            "lsp_enabled" => {
                "Enable language servers (LSP) from settings and extensions. Changes apply to open files immediately."
            }
            "source_control_enabled" => {
                "Enable Git changes, history, blame and file decorations. Turn off to stop background Git work on slow or shared disks. Editing, saving and undo still work."
            }
            "diff_algorithm" => {
                "Smart detects moved lines and aligns related edits with word-level highlights. Classic uses the original Myers diff and character highlights."
            }
            "source_control_show_untracked" => {
                "Show untracked files in Source Control, include them in its change count, and show their Git badges in Explorer and change markers in the editor. Turn off to skip untracked-file scanning and automatic diffs on local and SSH folders. Tracked changes stay visible. Remembered across restarts."
            }
            "lsp_diagnostic_delay_ms" => {
                "Wait this many milliseconds after the last edit before displaying updated LSP problems, underlines, and error messages. Completion stays responsive. Default: 1000. Set to 0 for immediate updates (maximum 10000)."
            }
            "tab_size" => "Number of spaces a tab character visually uses in the editor.",
            "animation_duration_ms" => {
                "Fallback duration for decorative effects in milliseconds (1–5000). Copy Animation has its own duration."
            }
            "animation_copy" => {
                "Briefly fade the selected code highlight out and back after Copy (Ctrl+C, Edit menu, or Command Palette). Enabled by default. Only visible selected cells animate; editing and clipboard contents stay unchanged. Runs locally in SSH mode."
            }
            "animation_copy_duration_ms" => {
                "Total time in milliseconds for the copy highlight to fade out and return (1–5000). Default: 220. A new copy restarts the animation. Has no effect when Copy Animation is off."
            }
            "animation_startup" => {
                "When VTCode opens, the workbench rises into place from the bottom in staggered columns, each led by a bright glyph that settles into the real text and theme colours. Any key or click skips it. Off by default."
            }
            "animation_startup_duration_ms" => {
                "Total time in milliseconds for the startup animation (1–5000). Default: 1500. Has no effect when Startup Animation is off."
            }
            "animation_exit" => {
                "When VTCode quits, the screen drains downward column by column back into the terminal. Any key or click skips it. Off by default."
            }
            "animation_exit_duration_ms" => {
                "Total time in milliseconds for the exit animation (1–5000). Default: 1500. Has no effect when Exit Animation is off."
            }
            "animation_cursor_smear_when_typing" => {
                "Apply a compact smear to the caret while typing and editing text. Requires Cursor Smear. Off by default."
            }
            "animation_fps" => {
                "Maximum animation frame rate (15–120). Only active effects request extra frames."
            }
            "animation_intensity" => {
                "Strength of animation highlights, from subtle (5) to vivid (100)."
            }
            "animation_scope_bubble_languages" => {
                "Choose parsing styles and delimiter pairs for custom or built-in languages. Folder rules override the same User language."
            }
            "animation_scope_bubble_tight" => {
                "Follow indentation and line endings closely. Turn off to keep each side outside the code without entering its internal whitespace."
            }
            "animation_scope_bubble_fill" => {
                "After the full scope outline is drawn, animate a subtle background color inward across the code. Uses Scope Bubble Duration and Intensity. The fill stays visible inside the scope and fades when leaving it. Off by default."
            }
            "animation_scope_bubble_disabled_languages" => {
                "Disable Scope Bubble for comma-separated language names or IDs, such as python, cpp, or JavaScript. Names are case-insensitive; an empty list allows every language. Folder values replace the Global list."
            }
            "use_tabs" => "Insert tab characters instead of spaces when indenting.",
            "word_wrap" => {
                "Default for files without a word wrap preference. Toggle Word Wrap in an editor to set it for that file type or untitled document."
            }
            "word_wrap_column" => "Column at which to wrap lines (0 = viewport width).",
            "whitespace" => {
                "Controls rendering of whitespace: None, Boundary (tabs, indentation, repeated and trailing spaces), Selection (only selected), Trailing, All."
            }
            "comment_whitespace" => {
                "Render spaces as dots and tabs as arrows inside syntax-recognized comments. Defaults to All. Inherit uses Render Whitespace; other modes override it only inside comments."
            }
            "read_only" => "Prevent text edits in the active editor tab.",
            "quick_suggestions" => {
                "Show suggestions from VTComplete, GPTComplete, and language servers while typing. Ctrl+Space opens the suggestion list and Alt+I requests an inline prediction."
            }
            "hover_enabled" => "Show language information when the pointer rests over editor text.",
            "vim_mode" => {
                "Edit with Vim keybindings: Normal, Insert, Visual and Replace modes, operators, text objects, registers, macros, marks, :commands and a vimrc. Everything stays reachable from the keyboard. Off by default."
            }
            "vim_ctrl_keys" => {
                "Let Vim mode handle Ctrl keys such as Ctrl+D, Ctrl+U, Ctrl+V, Ctrl+W and Ctrl+R. Turn off to keep VTCode's Ctrl shortcuts in Normal mode."
            }
            "vim_system_clipboard" => {
                "Yank, delete and put through the system clipboard, like :set clipboard=unnamedplus."
            }
            "format_on_type" => {
                "When Language Server is the chosen formatter, adjust text after supported trigger characters. New lines are never formatted by this setting. External tools run on Format Document or Format on Save."
            }
            "theme" => "Select the active color theme for the whole editor.",
            "explorer" => "Show or hide the left sidebar explorer.",
            "sidebar_auto_hide" => {
                "Move the pointer to the sidebar edge or Activity Bar to reveal it. Moving away hides the sidebar and returns keyboard focus to the editor. Menus and active drags keep it open. Off by default."
            }
            "sidebar_auto_hide_animation" => {
                "Animate the sidebar as it opens and closes with Auto-hide Sidebar. On by default."
            }
            "sidebar_auto_hide_animation_duration_ms" => {
                "Set the duration of a full sidebar transition in milliseconds (1–5000). Defaults to 180 ms."
            }
            "show_open_editors" => "Show the Open Editors section above the file tree.",
            "minimap" => "Show or hide the minimap preview in editor panes.",
            "minimap_width" => "Set the minimap width in characters.",
            "minimap_overview" => {
                "Show the whole file in the minimap while idle, with every change marked. Scrolling zooms in to the detailed view, which zooms back out shortly after scrolling stops."
            }
            "line_numbers" => "Show absolute line numbers in the editor gutter.",
            "relative_lines" => "Show relative line numbers for faster motion navigation.",
            "panel" => "Show or hide the bottom panel (Output/Problems/Terminal).",
            "panel_height" => "Set the bottom panel height.",
            "sidebar_pos" => "Choose whether the sidebar is on the left or right side.",
            "zen" => "Toggle zen mode to reduce UI chrome.",
            "activity_bar" => {
                "Show the Activity Bar for Explorer, Search, Source Control, Remote, Extensions, and Settings."
            }
            "update_mode" => {
                "Notify checks for updates now and then. Manual checks only when you ask. None turns updates off. Updates download only when you choose to."
            }
            "activity_bar_position" => {
                "Place the Activity Bar above the sidebar contents or along the left edge. Defaults to Top."
            }
            "indent_rainbow" => "Color indentation levels for easier nesting visibility.",
            "color_preview" => {
                "Show inline color swatches for hex, rgb(), and rgba() color values."
            }
            "bracket_pair_colorization" => "Color matching bracket pairs by nesting depth.",
            "highlight_words_across_tabs" => {
                "Highlight the active editor's selected text or cursor word in visible tabs, split panes, and detached windows in this workspace. Uses Match Case and Whole Word from Find. Off by default."
            }
            "error_lens" => {
                "Show extra messages at the end of lines containing TODO, FIXME, HACK, BUG, or NOTE markers, plus inline language-server diagnostics. Off by default."
            }
            "inlay_hints" => {
                "Show type, parameter, and other inline hints supplied by the language server."
            }
            "code_lens" => {
                "Show actionable reference and implementation information supplied by the language server."
            }
            "semantic_highlighting" => {
                "Use semantic tokens from the language server to refine syntax colors."
            }
            "sticky_scroll" => "Keep scope headers visible while scrolling large files.",
            "sticky_scroll_max" => "Maximum number of sticky scroll lines (1-5).",
            "scroll_past_end" => "Allow scrolling past the last line of the file.",
            "focus_mode" => "Dim unfocused UI regions to emphasize active content.",
            "word_count" => "Show live word count in the status bar.",
            "screencast_mode" => {
                "Show recent key presses in an overlay for demonstrations and recordings."
            }
            "max_global_search_results" => {
                "Maximum number of Search view results before truncating the list."
            }
            "large_file_confirmation_mb" => {
                "File size in MiB above which a tab asks before it reads the file, or downloads it over SSH. Use 0 to never ask."
            }
            "large_file_threshold_mb" => {
                "File size in MiB above which syntax, language services, Git diff, wrapping, and whole-file analysis are paused. Editing, scrolling, saving, search, line numbers, and the bounded minimap remain available."
            }
            "large_file_analysis_timeout_ms" => {
                "Maximum time automatic rich analysis may run before those features are paused for the current file."
            }
            "search_case_sensitive" => "Use case-sensitive matching in in-file Find.",
            "search_whole_word" => "Match complete words in in-file Find.",
            "search_regex" => "Interpret in-file Find text as a regular expression.",
            "search_preserve_case" => {
                "Preserve the capitalization pattern of each match when replacing within a file."
            }
            "global_search_case_sensitive" => "Use case-sensitive matching in folder search.",
            "global_search_whole_word" => "Match complete words in folder search.",
            "global_search_regex" => "Interpret folder search text as a regular expression.",
            "global_search_preserve_case" => {
                "Preserve the capitalization pattern of each match when replacing across files."
            }
            "search_debounce_ms" => {
                "Delay in milliseconds after typing in folder search or its include/exclude fields before searching. Set to 0 to search immediately. Find within a file stays instant."
            }
            "rulers" => "Choose visible column rulers (for example 80 and 120).",
            "trim_trailing" => "Remove trailing whitespace when saving files.",
            "format_on_save" => {
                "Run the selected formatter before saving. Choose a formatter the first time you format each language."
            }
            "formatters" => {
                "Choose and remember a formatter for each language: Language Server, External Command, or Disabled. Independent of completion and diagnostics. Configure the executable and arguments here."
            }
            "language_associations" => {
                "Associate a filename or extension with a file type for file icons, syntax highlighting, language servers, and formatting. Supports *.py, *.d.ts, *.{c,h}, Dockerfile.*, and exact filenames. Exact filenames take priority over patterns; explicit associations override built-in file types. Save globally or for this folder; remove a rule to restore the inherited or automatic type."
            }
            "final_newline" => "Ensure a newline exists at the end of saved files.",
            "indent_guides" => "Show vertical guides at indentation levels.",
            "breadcrumbs" => "Show breadcrumbs navigation above the editor.",
            "status_bar" => "Show or hide the status bar at the bottom.",
            "clock_position" => {
                "Show local time in the top menu bar or bottom status bar. Top right puts the clock beside Review and Agent Chat. Off by default."
            }
            "clock_show_date" => {
                "Show the date (YYYY-MM-DD) before the time when the clock is on and space allows."
            }
            "tab_bar" => "Show or hide the tab bar at the top of the editor.",
            "dock_style_tabs" => {
                "Size tabs to their titles, up to 32 columns each. Hover to expand a title. Scroll when the compact tabs no longer fit. Off by default."
            }
            "dock_tab_alignment" => {
                "Center Dock-Style Tabs or align them to the left when the tab bar has extra space."
            }
            "compact_tab_names" => {
                "Show the start of filenames and use distinguishing text when names are similar. Hover over a tab to see its full name. Off by default."
            }
            "compact_tab_name_width" => {
                "Maximum width of a compact tab title in terminal columns, including any ellipsis."
            }
            "preview_tabs" => {
                "Browse files in Explorer and workspace search using a reusable italic preview tab. Click an Explorer file again, double-click its tab, or edit it to keep it open."
            }
            "mouse_back_forward" => {
                "Use the mouse side buttons to go back and forward through editor locations."
            }
            "menu_bar" => "Show or hide the menu bar.",
            "cursor_style" => "Set the cursor shape: Line, Block, or Underline.",
            "cursor_blinking" => "Enable cursor blinking animation.",
            "cursor_surrounding_lines" => {
                "Keep at least this many visible lines above and below the cursor while scrolling."
            }
            "scroll_speed" => {
                "Rows per mouse wheel step (1–10). Document scrolling animates steps above one row."
            }
            "auto_save_mode" => "Controls when files are automatically saved.",
            "auto_save_delay" => {
                "Delay in milliseconds before auto-saving after the last edit (minimum 100)."
            }
            _ => "",
        }
    }

    pub(crate) fn wrap_setting_text_for_width(text: &str, width: usize) -> Vec<String> {
        let width = width.max(1);
        let mut lines = Vec::new();
        let mut current = String::new();
        let mut current_len = 0usize;

        let push_word_chunks = |word: &str, out: &mut Vec<String>| {
            let mut chunk = String::new();
            let mut chunk_len = 0usize;
            for ch in word.chars() {
                if chunk_len >= width {
                    out.push(std::mem::take(&mut chunk));
                    chunk_len = 0;
                }
                chunk.push(ch);
                chunk_len += 1;
            }
            if !chunk.is_empty() {
                out.push(chunk);
            }
        };

        for word in text.split_whitespace() {
            let word_len = word.chars().count();
            if current_len == 0 {
                if word_len <= width {
                    current.push_str(word);
                    current_len = word_len;
                } else {
                    push_word_chunks(word, &mut lines);
                }
                continue;
            }

            if current_len + 1 + word_len <= width {
                current.push(' ');
                current.push_str(word);
                current_len += 1 + word_len;
            } else {
                lines.push(std::mem::take(&mut current));
                current_len = 0;
                if word_len <= width {
                    current.push_str(word);
                    current_len = word_len;
                } else {
                    push_word_chunks(word, &mut lines);
                }
            }
        }

        if !current.is_empty() {
            lines.push(current);
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines
    }

    pub(crate) fn setting_description_lines(
        label: &str,
        setting_id: &str,
        width: usize,
    ) -> Vec<String> {
        let desc = Self::setting_description(setting_id);
        let mut lines = vec![label.to_string()];
        if !desc.is_empty() {
            // The checkbox occupies three cells plus a space. Reserve that
            // indent on every description line, including wrapped lines.
            let width = if Self::setting_field_kind(setting_id) == "checkbox" {
                width.saturating_sub(4)
            } else {
                width
            };
            lines.extend(Self::wrap_setting_text_for_width(desc, width));
        }
        lines
    }

    pub(crate) fn setting_row_gap(_width: usize) -> usize {
        1
    }

    #[cfg(test)]
    pub(crate) fn setting_visual_height(label: &str, setting_id: &str, width: usize) -> usize {
        let lines = Self::setting_description_lines(label, setting_id, width).len();
        crate::settings_layout::visual_height(Self::setting_field_kind(setting_id), lines, width)
    }

    pub(crate) fn animation_setting_section(setting_id: &str) -> Option<&'static str> {
        match setting_id {
            "animation_cursor_smear_when_typing" => return Some("Cursor"),
            "animation_copy" | "animation_copy_duration_ms" => return Some("Editing"),
            "animation_startup"
            | "animation_startup_duration_ms"
            | "animation_exit"
            | "animation_exit_duration_ms" => return Some("Startup & Exit"),
            _ => {}
        }
        let effect = AnimationSettings::effect_for_id(setting_id)
            .or_else(|| AnimationSettings::effect_for_duration_id(setting_id))
            .or_else(|| AnimationSettings::effect_for_intensity_id(setting_id))
            .or_else(|| {
                setting_id
                    .starts_with("animation_scope_bubble_")
                    .then_some(AnimationEffect::ScopeConnector)
            });
        let control_heading = match setting_id {
            "animation_duration_ms" | "animation_fps" | "animation_intensity" => {
                Some("heading_animation_timing")
            }
            _ => None,
        };
        ANIMATION_SECTIONS
            .iter()
            .find_map(|(label, heading_id, effects)| {
                (control_heading == Some(*heading_id)
                    || effect.is_some_and(|effect| effects.contains(&effect)))
                .then_some(*label)
            })
    }

    pub(crate) fn settings_filtered_indices_for_category(&self, category_idx: usize) -> Vec<usize> {
        self.settings_filtered_indices_with_items(category_idx, &self.settings_items())
    }

    fn shortcut_matches(&self, id: &str, value: &str, query: &str, include_when: bool) -> bool {
        let Some(binding) = crate::ui_settings_shortcuts::binding_index(id)
            .and_then(|index| self.keybindings.get(index))
        else {
            return false;
        };
        crate::app::contains_ignore_case(binding.label, query)
            || crate::app::contains_ignore_case(value, query)
            || crate::app::contains_ignore_case(binding.id, query)
            || (include_when && crate::app::contains_ignore_case(binding.when().text(), query))
    }

    pub(crate) fn settings_filtered_indices_with_items(
        &self,
        category_idx: usize,
        items: &[(String, String, String)],
    ) -> Vec<usize> {
        let query = self.settings_editor_search.trim();

        // VS Code's Settings search is global: the category tree scopes normal
        // browsing, but it must not hide matches from other pages while a query
        // is present.
        if !query.is_empty() {
            return items
                .iter()
                .enumerate()
                .filter(|(_, (label, value, id))| {
                    if id.starts_with("heading_") {
                        return false;
                    }
                    let category_idx = Self::settings_category_for_id(id);
                    let category = Self::settings_categories()
                        .get(category_idx)
                        .copied()
                        .unwrap_or("");
                    let child = Self::settings_section_for_id(id).unwrap_or("");
                    let searchable_id = id.replace('_', " ");
                    crate::app::contains_ignore_case(label, query)
                        || self.shortcut_matches(id, value, query, true)
                        || Self::setting_json_key(id)
                            .is_some_and(|key| crate::app::contains_ignore_case(key, query))
                        || crate::app::contains_ignore_case(Self::setting_description(id), query)
                        || crate::app::contains_ignore_case(&searchable_id, query)
                        || crate::app::contains_ignore_case(category, query)
                        || crate::app::contains_ignore_case(child, query)
                        || ADDITIONAL_SETTING_PLACEMENTS.iter().any(
                            |&(setting_id, category, section)| {
                                id == setting_id
                                    && (crate::app::contains_ignore_case(
                                        SETTINGS_CATEGORIES[category],
                                        query,
                                    ) || crate::app::contains_ignore_case(section, query))
                            },
                        )
                })
                .map(|(idx, _)| idx)
                .collect();
        }

        if category_idx >= Self::settings_categories().len() {
            return Vec::new();
        }
        if category_idx == SETTINGS_ALL_CATEGORY {
            return (0..items.len()).collect();
        }
        let filter = self.shortcut_filter.query.trim();
        if category_idx == crate::ui_settings_shortcuts::CATEGORY && !filter.is_empty() {
            // A group search like "terminal" would otherwise match every
            // command with !terminalFocus. The full condition stays searchable.
            let terms: Vec<_> = filter
                .split_whitespace()
                .map(|term| {
                    let in_group_name = SHORTCUT_GROUPS
                        .iter()
                        .any(|(name, _)| crate::app::contains_ignore_case(name, term));
                    (term, !in_group_name)
                })
                .collect();
            let mut group = "";
            return items
                .iter()
                .enumerate()
                .filter(|(_, (label, value, id))| {
                    if id.starts_with("heading_kb_") {
                        group = label.trim_matches(['─', ' ']);
                    }
                    id.starts_with("kb_")
                        && terms.iter().all(|&(term, include_when)| {
                            crate::app::contains_ignore_case(group, term)
                                || self.shortcut_matches(id, value, term, include_when)
                        })
                })
                .map(|(index, _)| index)
                .collect();
        }
        let selected_section = self.settings_selected_section(category_idx);
        let is_common_category = category_idx == 0;
        const COMMON_SETTING_IDS: &[&str] = &[
            "tab_size",
            "word_wrap",
            "theme",
            "explorer",
            "minimap",
            "breadcrumbs",
            "format_on_save",
            "trim_trailing",
            "auto_save_mode",
        ];
        let mut filtered: Vec<_> = items
            .iter()
            .enumerate()
            .filter(|(_, (_, _, id))| {
                if is_common_category {
                    if !COMMON_SETTING_IDS.contains(&id.as_str()) {
                        return false;
                    }
                    return true;
                }
                if Self::settings_category_for_id(id) != category_idx {
                    return false;
                }
                if let Some(section) = selected_section {
                    return !id.starts_with("heading_")
                        && Self::settings_section_for_id(id) == Some(section);
                }
                !id.starts_with("heading_")
                    || id.starts_with("heading_kb_")
                    || id.starts_with("heading_animation_")
            })
            .map(|(idx, _)| idx)
            .collect();
        for &(setting_id, category, section) in ADDITIONAL_SETTING_PLACEMENTS {
            if category != category_idx
                || selected_section.is_some_and(|selected| selected != section)
            {
                continue;
            }
            let Some(index) = items.iter().position(|(_, _, id)| id == setting_id) else {
                continue;
            };
            let position = filtered
                .iter()
                .rposition(|&idx| {
                    Self::settings_section_for_category(&items[idx].2, category_idx)
                        == Some(section)
                })
                .map_or(filtered.len(), |position| position + 1);
            filtered.insert(position, index);
        }
        filtered
    }

    pub(crate) fn ensure_settings_selection_visible(&mut self) {
        let items = self.settings_items();
        let filtered =
            self.settings_filtered_indices_with_items(self.settings_category_selected, &items);
        if filtered.is_empty() {
            self.settings_selected = usize::MAX;
            self.settings_editor_scroll = 0;
            self.settings_reveal_selected = false;
            return;
        }
        if !filtered.contains(&self.settings_selected)
            || items
                .get(self.settings_selected)
                .is_none_or(|(_, _, id)| id.starts_with("heading_"))
        {
            if let Some(&first) = filtered
                .iter()
                .find(|&&idx| !items[idx].2.starts_with("heading_"))
            {
                self.settings_selected = first;
            }
            self.settings_editor_scroll = 0;
            self.settings_reveal_selected = false;
            return;
        }
        let Some(area) = self.settings_sidebar_area.filter(|area| !area.is_empty()) else {
            // Resolve after the first paint knows the actual wrapping width.
            self.settings_reveal_selected = true;
            return;
        };
        self.settings_reveal_selected = false;
        let layout = self.settings_layout_cache.get(
            &items,
            &filtered,
            area.width.saturating_sub(3) as usize,
        );
        let height = area.height as usize;
        let mut scroll = self.settings_editor_scroll.min(layout.max_scroll(height));
        if let Some(row) = layout.row_for_item(self.settings_selected) {
            let control = row.start + row.control;
            if control < scroll {
                scroll = row
                    .start
                    .max(control.saturating_add(1).saturating_sub(height));
            } else if control >= scroll + height {
                scroll = control + 1 - height;
            }
        }
        self.settings_editor_scroll = scroll.min(layout.max_scroll(height));
    }

    /// Get settings items: (label, current_value_str, setting_id)
    pub(crate) fn settings_items(&self) -> Vec<(String, String, String)> {
        let mut animation_settings = AnimationSettings::default();
        animation_settings.apply(&self.selected_scope_settings());
        let tab_size = self.default_tab_size;
        let word_wrap = self.default_word_wrap;
        let whitespace = self.default_whitespace_mode;
        let read_only = self.default_read_only;
        let use_tabs = self.default_use_tabs;
        let show_activity_bar = if self.zen_mode {
            self.zen_pre_state.is_none_or(|state| state.5)
        } else {
            self.show_activity_bar
        };
        let on_off = |b: bool| -> String { if b { "On".into() } else { "Off".into() } };
        let theme_name = self.theme_name.as_str();
        let rulers_str = if self.rulers.is_empty() {
            "None".to_string()
        } else {
            self.rulers
                .iter()
                .enumerate()
                .fold(String::new(), |mut acc, (i, r)| {
                    if i > 0 {
                        acc.push_str(", ");
                    }
                    acc.push_str(&r.to_string());
                    acc
                })
        };
        let mut items: Vec<(String, String, String)> = vec![
            // === Editor ===
            (
                "── Editor ──".into(),
                String::new(),
                "heading_editor".into(),
            ),
            ("Tab Size".into(), tab_size.to_string(), "tab_size".into()),
            (
                "Indent Using Tabs".into(),
                on_off(use_tabs),
                "use_tabs".into(),
            ),
            (
                "Default Word Wrap".into(),
                on_off(word_wrap),
                "word_wrap".into(),
            ),
            (
                "Word Wrap Column".into(),
                if self.word_wrap_column == 0 {
                    "viewport".to_string()
                } else {
                    self.word_wrap_column.to_string()
                },
                "word_wrap_column".into(),
            ),
            (
                "Render Whitespace".into(),
                whitespace.name().to_string(),
                "whitespace".into(),
            ),
            (
                "Whitespace in Comments".into(),
                self.comment_whitespace_mode
                    .map_or("Inherit", |mode| mode.name())
                    .to_string(),
                "comment_whitespace".into(),
            ),
            ("Read Only".into(), on_off(read_only), "read_only".into()),
            (
                "Vim Mode".into(),
                on_off(self.vim.enabled),
                "vim_mode".into(),
            ),
            (
                "Vim: Use Ctrl Keys".into(),
                on_off(self.vim_ctrl_keys_setting),
                "vim_ctrl_keys".into(),
            ),
            (
                "Vim: Use System Clipboard".into(),
                on_off(self.vim_clipboard_setting),
                "vim_system_clipboard".into(),
            ),
            (
                "Hover".into(),
                on_off(self.hover_enabled),
                "hover_enabled".into(),
            ),
            (
                "Format On Type".into(),
                on_off(self.on_type_formatting_enabled),
                "format_on_type".into(),
            ),
            // === Appearance ===
            (
                "── Appearance ──".into(),
                String::new(),
                "heading_appearance".into(),
            ),
            ("Color Theme".into(), theme_name.to_string(), "theme".into()),
            (
                "Show Explorer".into(),
                on_off(self.show_explorer),
                "explorer".into(),
            ),
            (
                "Auto-hide Sidebar".into(),
                on_off(self.sidebar_auto_hide.enabled),
                "sidebar_auto_hide".into(),
            ),
            (
                "Auto-hide Sidebar Animation".into(),
                on_off(self.sidebar_auto_hide.animation_enabled),
                "sidebar_auto_hide_animation".into(),
            ),
            (
                "Auto-hide Sidebar Animation Duration".into(),
                self.sidebar_auto_hide.animation_duration_ms.to_string(),
                "sidebar_auto_hide_animation_duration_ms".into(),
            ),
            (
                "Show Open Editors".into(),
                on_off(self.show_open_editors),
                "show_open_editors".into(),
            ),
            (
                "Show Minimap".into(),
                on_off(self.show_minimap),
                "minimap".into(),
            ),
            (
                "Minimap Width".into(),
                self.minimap_width.to_string(),
                "minimap_width".into(),
            ),
            (
                "Minimap Whole-File Overview".into(),
                on_off(self.minimap_overview),
                "minimap_overview".into(),
            ),
            (
                "Show Line Numbers".into(),
                on_off(self.show_line_numbers),
                "line_numbers".into(),
            ),
            (
                "Relative Line Numbers".into(),
                on_off(self.relative_line_numbers),
                "relative_lines".into(),
            ),
            (
                "Show Indent Guides".into(),
                on_off(self.show_indent_guides),
                "indent_guides".into(),
            ),
            (
                "Show Activity Bar".into(),
                on_off(show_activity_bar),
                "activity_bar".into(),
            ),
            (
                "Activity Bar Position".into(),
                self.activity_bar_position.label().into(),
                "activity_bar_position".into(),
            ),
            (
                "Update Mode".into(),
                self.update_mode.label().into(),
                "update_mode".into(),
            ),
            (
                "Show Breadcrumbs".into(),
                on_off(self.show_breadcrumbs),
                "breadcrumbs".into(),
            ),
            (
                "Show Status Bar".into(),
                on_off(self.show_status_bar),
                "status_bar".into(),
            ),
            (
                "Clock Position".into(),
                self.clock.position.label().into(),
                "clock_position".into(),
            ),
            (
                "Show Date with Clock".into(),
                on_off(self.clock.show_date),
                "clock_show_date".into(),
            ),
            (
                "Show Tab Bar".into(),
                on_off(self.show_tab_bar),
                "tab_bar".into(),
            ),
            (
                "Dock-Style Tabs".into(),
                on_off(self.dock_style_tabs),
                "dock_style_tabs".into(),
            ),
            (
                "Dock Tab Alignment".into(),
                self.dock_tab_alignment.label().into(),
                "dock_tab_alignment".into(),
            ),
            (
                "Compact Tab Names".into(),
                on_off(self.compact_tab_names),
                "compact_tab_names".into(),
            ),
            (
                "Compact Tab Name Width".into(),
                self.compact_tab_name_width.to_string(),
                "compact_tab_name_width".into(),
            ),
            (
                "Preview Tabs".into(),
                on_off(self.enable_preview_tabs),
                "preview_tabs".into(),
            ),
            (
                "Mouse Back/Forward Navigation".into(),
                on_off(self.mouse_back_forward_to_navigate),
                "mouse_back_forward".into(),
            ),
            (
                "Show Menu Bar".into(),
                on_off(self.show_menu_bar),
                "menu_bar".into(),
            ),
            (
                "Show Bottom Panel".into(),
                on_off(self.show_panel),
                "panel".into(),
            ),
            (
                "Panel Height".into(),
                self.panel_height.to_string(),
                "panel_height".into(),
            ),
            (
                "Sidebar Position".into(),
                if self.sidebar_right { "Right" } else { "Left" }.into(),
                "sidebar_pos".into(),
            ),
            ("Zen Mode".into(), on_off(self.zen_mode), "zen".into()),
            // === Features ===
            (
                "── Features ──".into(),
                String::new(),
                "heading_features".into(),
            ),
            (
                "Indent Rainbow".into(),
                on_off(self.indent_rainbow),
                "indent_rainbow".into(),
            ),
            (
                "Color Preview".into(),
                on_off(self.show_color_preview),
                "color_preview".into(),
            ),
            (
                "Bracket Pair Colorization".into(),
                on_off(self.bracket_pair_colorization),
                "bracket_pair_colorization".into(),
            ),
            (
                "Highlight Words Across Tabs".into(),
                on_off(self.highlight_words_across_tabs),
                "highlight_words_across_tabs".into(),
            ),
            (
                "Error Lens".into(),
                on_off(self.error_lens),
                "error_lens".into(),
            ),
            (
                "Inlay Hints".into(),
                on_off(self.show_inlay_hints),
                "inlay_hints".into(),
            ),
            (
                "Code Lens".into(),
                on_off(self.show_code_lenses),
                "code_lens".into(),
            ),
            (
                "Semantic Highlighting".into(),
                on_off(self.show_semantic_tokens),
                "semantic_highlighting".into(),
            ),
            (
                "Sticky Scroll".into(),
                on_off(self.sticky_scroll),
                "sticky_scroll".into(),
            ),
            (
                "Sticky Scroll Max Lines".into(),
                self.sticky_scroll_max.to_string(),
                "sticky_scroll_max".into(),
            ),
            (
                "Scroll Past End".into(),
                on_off(self.scroll_past_end),
                "scroll_past_end".into(),
            ),
            (
                "Focus Mode".into(),
                on_off(self.focus_mode),
                "focus_mode".into(),
            ),
            (
                "Word Count in Status Bar".into(),
                on_off(self.show_word_count),
                "word_count".into(),
            ),
            (
                "Screencast Mode".into(),
                on_off(self.screencast_mode),
                "screencast_mode".into(),
            ),
            ("Column Rulers".into(), rulers_str, "rulers".into()),
            // === Search ===
            (
                "── Search ──".into(),
                String::new(),
                "heading_search".into(),
            ),
            (
                "Find: Match Case".into(),
                on_off(self.search_case_sensitive),
                "search_case_sensitive".into(),
            ),
            (
                "Find: Match Whole Word".into(),
                on_off(self.search_whole_word),
                "search_whole_word".into(),
            ),
            (
                "Find: Use Regular Expression".into(),
                on_off(self.search_regex),
                "search_regex".into(),
            ),
            (
                "Find: Preserve Case on Replace".into(),
                on_off(self.search_preserve_case),
                "search_preserve_case".into(),
            ),
            (
                "Folder Search: Match Case".into(),
                on_off(self.global_search_case_sensitive),
                "global_search_case_sensitive".into(),
            ),
            (
                "Folder Search: Match Whole Word".into(),
                on_off(self.global_search_whole_word),
                "global_search_whole_word".into(),
            ),
            (
                "Folder Search: Use Regular Expression".into(),
                on_off(self.global_search_regex),
                "global_search_regex".into(),
            ),
            (
                "Folder Search: Preserve Case on Replace".into(),
                on_off(self.global_search_preserve_case),
                "global_search_preserve_case".into(),
            ),
            (
                "Search: Debounce (ms)".into(),
                self.search_debounce_ms.to_string(),
                "search_debounce_ms".into(),
            ),
            (
                "Search: Exclude".into(),
                String::new(),
                "search_exclude".into(),
            ),
            (
                "Files: Exclude".into(),
                String::new(),
                "files_exclude".into(),
            ),
            (
                "Search View Max Results".into(),
                self.max_global_search_results.to_string(),
                "max_global_search_results".into(),
            ),
            // === Save ===
            ("── Save ──".into(), String::new(), "heading_save".into()),
            (
                "Ask Before Opening Files Over (MB)".into(),
                self.large_file_confirmation_mb.to_string(),
                "large_file_confirmation_mb".into(),
            ),
            (
                "Large File Threshold (MB)".into(),
                self.large_file_threshold_mb.to_string(),
                "large_file_threshold_mb".into(),
            ),
            (
                "Rich Analysis Timeout (ms)".into(),
                self.large_file_analysis_timeout_ms.to_string(),
                "large_file_analysis_timeout_ms".into(),
            ),
            (
                "Trim Trailing Whitespace".into(),
                on_off(self.trim_trailing_on_save),
                "trim_trailing".into(),
            ),
            (
                "Format On Save".into(),
                on_off(self.format_on_save),
                "format_on_save".into(),
            ),
            (
                "Formatters".into(),
                "Configure…".into(),
                "formatters".into(),
            ),
            (
                "File Associations".into(),
                "Manage Associations…".into(),
                "language_associations".into(),
            ),
            (
                "Insert Final Newline".into(),
                on_off(self.insert_final_newline),
                "final_newline".into(),
            ),
            // === Cursor & Auto Save ===
            (
                "── Cursor & Auto Save ──".into(),
                String::new(),
                "heading_cursor".into(),
            ),
            (
                "Cursor Style".into(),
                match self.cursor_style {
                    crate::app::CursorStyle::Line => "Line",
                    crate::app::CursorStyle::Block => "Block",
                    crate::app::CursorStyle::Underline => "Underline",
                }
                .into(),
                "cursor_style".into(),
            ),
            (
                "Cursor Blinking".into(),
                on_off(self.cursor_blinking),
                "cursor_blinking".into(),
            ),
            (
                "Cursor Surrounding Lines".into(),
                self.default_cursor_surrounding_lines.to_string(),
                "cursor_surrounding_lines".into(),
            ),
            (
                "Scroll Speed".into(),
                self.scroll_speed.to_string(),
                "scroll_speed".into(),
            ),
            (
                "Auto Save".into(),
                match self.auto_save {
                    AutoSaveMode::Off => "Off",
                    AutoSaveMode::AfterDelay => "After Delay",
                    AutoSaveMode::OnFocusChange => "On Focus Change",
                    AutoSaveMode::OnWindowChange => "On Window Change",
                }
                .into(),
                "auto_save_mode".into(),
            ),
            (
                "Auto Save Delay (ms)".into(),
                self.auto_save_delay.to_string(),
                "auto_save_delay".into(),
            ),
        ];
        items.push((
            "Configured Agents".into(),
            " Manage Agents… (0) ".into(),
            "acp_agents".into(),
        ));
        items.push((
            "Enable Language Servers".into(),
            on_off(self.lsp_enabled),
            "lsp_enabled".into(),
        ));
        items.push((
            "Enable Source Control".into(),
            on_off(self.source_control_enabled),
            "source_control_enabled".into(),
        ));
        items.push((
            "Show Untracked Files".into(),
            on_off(self.sc_visibility.untracked),
            "source_control_show_untracked".into(),
        ));
        items.push((
            "Diff Algorithm".into(),
            self.diff_algorithm.label().into(),
            "diff_algorithm".into(),
        ));
        items.push((
            "Diagnostic Delay (ms)".into(),
            self.lsp_manager
                .diagnostic_publication
                .delay_ms()
                .to_string(),
            "lsp_diagnostic_delay_ms".into(),
        ));
        items.push((
            "Language Server Setup".into(),
            " Manage Servers… (0) ".into(),
            "lsp_servers".into(),
        ));
        for &(label, heading_id, effects) in ANIMATION_SECTIONS {
            items.push((format!("── {label} ──"), String::new(), heading_id.into()));
            if heading_id == "heading_animation_screen" {
                let scoped = self.selected_scope_settings();
                let duration = |value: Option<u64>| {
                    value
                        .unwrap_or(crate::screen_transition::DEFAULT_DURATION_MS)
                        .to_string()
                };
                items.push((
                    "Startup Animation".into(),
                    on_off(scoped.animation_startup.unwrap_or(false)),
                    "animation_startup".into(),
                ));
                items.push((
                    "Startup Animation Duration (ms)".into(),
                    duration(scoped.animation_startup_duration_ms),
                    "animation_startup_duration_ms".into(),
                ));
                items.push((
                    "Exit Animation".into(),
                    on_off(scoped.animation_exit.unwrap_or(false)),
                    "animation_exit".into(),
                ));
                items.push((
                    "Exit Animation Duration (ms)".into(),
                    duration(scoped.animation_exit_duration_ms),
                    "animation_exit_duration_ms".into(),
                ));
            }
            if heading_id == "heading_animation_editing" {
                let scoped = self.selected_scope_settings();
                items.push((
                    "Copy Animation".into(),
                    on_off(scoped.animation_copy.unwrap_or(true)),
                    "animation_copy".into(),
                ));
                items.push((
                    "Copy Animation Duration (ms)".into(),
                    scoped
                        .animation_copy_duration_ms
                        .unwrap_or(crate::copy_animation::DEFAULT_DURATION_MS)
                        .to_string(),
                    "animation_copy_duration_ms".into(),
                ));
            }
            for &effect in effects {
                items.push((
                    effect.label().into(),
                    on_off(animation_settings.enabled(effect)),
                    effect.id().into(),
                ));
                if effect == AnimationEffect::CursorSmear {
                    items.push((
                        "Apply cursor smear when typing".into(),
                        on_off(animation_settings.cursor_smear_when_typing),
                        "animation_cursor_smear_when_typing".into(),
                    ));
                }
                items.push((
                    format!("{} Duration (ms)", effect.label()),
                    animation_settings.duration(effect).to_string(),
                    effect.duration_id().into(),
                ));
                items.push((
                    format!("{} Intensity", effect.label()),
                    animation_settings.intensity(effect).to_string(),
                    effect.intensity_id().into(),
                ));
                if effect == AnimationEffect::ScopeConnector {
                    items.extend([(
                        "Scope Bubble: Tight Outline".into(),
                        on_off(animation_settings.scope_tight),
                        "animation_scope_bubble_tight".into(),
                    )]);
                    items.push((
                        "Scope Bubble: Background Fill".into(),
                        on_off(animation_settings.scope_fill),
                        "animation_scope_bubble_fill".into(),
                    ));
                    items.push((
                        "Scope Bubble: Language Rules".into(),
                        "Configure...".into(),
                        "animation_scope_bubble_languages".into(),
                    ));
                    items.push((
                        "Scope Bubble: Disabled Languages".into(),
                        animation_settings.scope_disabled_languages.join(", "),
                        "animation_scope_bubble_disabled_languages".into(),
                    ));
                }
            }
            if heading_id == "heading_animation_timing" {
                items.extend([(
                    "Maximum Frame Rate".into(),
                    animation_settings.fps.to_string(),
                    "animation_fps".into(),
                )]);
            }
        }
        items.extend([
            (
                "── Autocomplete ──".into(),
                String::new(),
                "heading_autocomplete".into(),
            ),
            (
                "Show Suggestions While Typing".into(),
                on_off(self.quick_suggestions),
                "quick_suggestions".into(),
            ),
        ]);
        items.extend(self.completion_setting_items());
        // === Keyboard Shortcuts ===
        items.push((
            "── Keyboard Shortcuts ──".into(),
            String::new(),
            "heading_shortcuts".into(),
        ));
        for (label, value, setting_id) in &self.keybinding_settings_cache {
            items.push((label.clone(), value.clone(), setting_id.clone()));
        }
        let selected_scope = self.selected_scope_settings();
        let scoped_bindings = Self::keybindings_for_settings(&selected_scope);
        let scoped = serde_json::to_value(selected_scope).ok();
        for (_, value, id) in &mut items {
            if id.starts_with("kb_") {
                if let Some(binding) = id
                    .strip_prefix("kb_")
                    .and_then(|index| index.parse::<usize>().ok())
                    .and_then(|index| scoped_bindings.get(index))
                {
                    *value = binding.display();
                }
                continue;
            }
            let Some(key) = Self::setting_json_key(id) else {
                continue;
            };
            if let Some(scoped_value) = scoped.as_ref().and_then(|settings| settings.get(key)) {
                *value = self.format_scoped_setting_value(id, scoped_value, value);
            }
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── settings_categories ──────────────────────────────────────────

    #[test]
    fn categories_count() {
        let cats = App::settings_categories();
        assert_eq!(cats.len(), 12);
        assert_eq!(cats[SETTINGS_AUTOCOMPLETE_CATEGORY], "Autocomplete");
    }

    #[test]
    fn all_settings_includes_every_control_and_search_can_be_cleared() {
        let mut app = App::test_new();
        app.rebuild_keybinding_settings_cache();
        app.select_settings_page(1, Some("Cursor"));
        app.select_settings_page(SETTINGS_ALL_CATEGORY, None);
        assert_eq!(App::settings_categories()[SETTINGS_ALL_CATEGORY], "All");
        assert_eq!(app.settings_selected_section(SETTINGS_ALL_CATEGORY), None);

        let items = app.settings_items();
        let all: Vec<_> = (0..items.len()).collect();
        assert_eq!(
            app.settings_filtered_indices_with_items(SETTINGS_ALL_CATEGORY, &items),
            all
        );
        assert!(items.iter().any(|(_, _, id)| id.starts_with("kb_")));
        assert!(all.contains(&app.settings_selected));
        assert!(!items[app.settings_selected].2.starts_with("heading_"));

        app.settings_editor_search = "Tab Size".into();
        let matches = app.settings_filtered_indices_with_items(SETTINGS_ALL_CATEGORY, &items);
        assert!(!matches.is_empty());
        assert!(matches.iter().all(|&index| items[index].2 == "tab_size"));
        app.settings_editor_search.clear();
        assert_eq!(
            app.settings_filtered_indices_with_items(SETTINGS_ALL_CATEGORY, &items),
            all
        );
    }

    #[test]
    fn animations_have_their_own_category_with_copy_and_sliding_tabs_on() {
        let mut app = App::test_new();
        app.settings_category_selected = 7;
        assert_eq!(App::settings_categories()[7], "Animations");
        let items = app.settings_items();
        let filtered = app.settings_filtered_indices_for_category(7);
        assert_eq!(
            items
                .iter()
                .find(|(_, _, id)| id == "animation_copy")
                .unwrap()
                .1,
            "On"
        );
        assert_eq!(
            items
                .iter()
                .find(|(_, _, id)| id == "animation_copy_duration_ms")
                .unwrap()
                .1,
            "220"
        );
        assert_eq!(
            filtered
                .iter()
                .filter(|&&index| !items[index].2.starts_with("heading_"))
                .count(),
            // Includes the whole-file minimap overview alongside the animation controls.
            AnimationEffect::ALL.len() * 3 + 13
        );
        let position = |id| {
            filtered
                .iter()
                .position(|&index| items[index].2 == id)
                .unwrap()
        };
        let overview = position("minimap_overview");
        assert!(position("heading_animation_navigation") < overview);
        assert!(overview < position("heading_animation_screen"));
        for (id, value) in [
            ("animation_startup", "Off"),
            ("animation_exit", "Off"),
            ("animation_startup_duration_ms", "1500"),
            ("animation_exit_duration_ms", "1500"),
        ] {
            assert_eq!(
                items.iter().find(|(_, _, item)| item == id).unwrap().1,
                value,
                "{id}"
            );
        }
        for effect in AnimationEffect::ALL {
            assert_eq!(App::settings_category_for_id(effect.id()), 7);
            assert_eq!(App::setting_field_kind(effect.id()), "checkbox");
            assert_eq!(App::setting_json_key(effect.id()), Some(effect.json_key()));
            assert_eq!(App::setting_description(effect.id()), effect.description());
            let index = items
                .iter()
                .position(|(_, _, id)| id == effect.id())
                .unwrap();
            assert!(filtered.contains(&index));
            assert_eq!(
                items[index].1,
                if effect == AnimationEffect::TabSlide {
                    "On"
                } else {
                    "Off"
                }
            );
            for id in [effect.duration_id(), effect.intensity_id()] {
                assert_eq!(App::setting_field_kind(id), "number");
                assert_eq!(App::settings_category_for_id(id), 7);
                assert!(!App::setting_description(id).is_empty());
                assert!(items.iter().any(|(_, _, candidate)| candidate == id));
            }
        }
        for id in ["animation_fps"] {
            assert_eq!(App::setting_field_kind(id), "number");
            assert_eq!(App::settings_category_for_id(id), 7);
        }
        let typing = "animation_cursor_smear_when_typing";
        assert_eq!(App::setting_field_kind(typing), "checkbox");
        assert_eq!(App::animation_setting_section(typing), Some("Cursor"));
        let index = items.iter().position(|(_, _, id)| id == typing).unwrap();
        assert!(filtered.contains(&index));
        assert_eq!(items[index].0, "Apply cursor smear when typing");
        assert_eq!(items[index].1, "Off");
        assert!(!items.iter().any(|(_, _, id)| matches!(
            id.as_str(),
            "animation_duration_ms"
                | "animation_intensity"
                | "animation_scope_bubble_glow"
                | "animation_scope_bubble_glow_duration_ms"
        )));
        for (id, expected) in [
            ("animation_scope_bubble_tight", "On"),
            ("animation_scope_bubble_fill", "Off"),
        ] {
            assert_eq!(App::setting_field_kind(id), "checkbox");
            assert_eq!(
                items
                    .iter()
                    .find(|(_, _, candidate)| candidate == id)
                    .unwrap()
                    .1,
                expected
            );
        }
        app.settings_category_collapsed[7] = false;
        assert!(
            app.settings_category_visual_rows()
                .contains(&(7, true, "Code Structure"))
        );
    }

    #[test]
    fn animations_are_searchable_from_other_categories() {
        let mut app = App::test_new();
        app.settings_editor_search = "endif".into();
        let items = app.settings_items();
        let filtered = app.settings_filtered_indices_for_category(0);
        assert!(
            filtered
                .iter()
                .any(|&index| items[index].2 == "animation_scope_connector")
        );
        for query in ["Animations", "whole-file overview"] {
            app.settings_editor_search = query.into();
            let matches = app.settings_filtered_indices_for_category(0);
            assert_eq!(
                matches
                    .iter()
                    .filter(|&&index| items[index].2 == "minimap_overview")
                    .count(),
                1,
                "{query}",
            );
        }
        app.settings_editor_search = "code structure".into();
        let filtered = app.settings_filtered_indices_for_category(0);
        let ids: Vec<_> = filtered
            .iter()
            .map(|&index| items[index].2.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "animation_scope_connector",
                "animation_scope_connector_duration_ms",
                "animation_scope_connector_intensity",
                "animation_scope_bubble_tight",
                "animation_scope_bubble_fill",
                "animation_scope_bubble_languages",
                "animation_scope_bubble_disabled_languages",
            ]
        );
    }

    #[test]
    fn animation_controls_display_the_selected_scope_and_legacy_fallbacks() {
        let mut app = App::test_new();
        app.settings_global.animation_duration_ms = Some(390);
        app.settings_global.animation_intensity = Some(61);
        app.settings_workspace.animation_scope_bubble_duration_ms = Some(870);
        app.settings_workspace.animation_scope_bubble_intensity = Some(93);
        app.settings_workspace.animation_scope_bubble_tight = Some(false);
        app.apply_effective_settings();
        for (scope, duration, intensity, tight) in [
            (crate::settings::SettingsScope::Global, "390", "61", "On"),
            (
                crate::settings::SettingsScope::Workspace,
                "870",
                "93",
                "Off",
            ),
        ] {
            app.settings_scope = scope;
            let items = app.settings_items();
            for (id, expected) in [
                ("animation_scope_connector_duration_ms", duration),
                ("animation_scope_connector_intensity", intensity),
                ("animation_scope_bubble_tight", tight),
                ("animation_cursor_smear_duration_ms", "390"),
            ] {
                assert_eq!(
                    items
                        .iter()
                        .find(|(_, _, candidate)| candidate == id)
                        .unwrap()
                        .1,
                    expected
                );
            }
        }
    }

    #[test]
    fn categories_first_is_commonly_used() {
        assert_eq!(App::settings_categories()[0], "Commonly Used");
    }

    #[test]
    fn categories_includes_agent_chat_page() {
        let cats = App::settings_categories();
        assert_eq!(cats[6], "Agent Chat");
    }

    #[test]
    fn categories_contains_keyboard_shortcuts() {
        assert!(App::settings_categories().contains(&"Keyboard Shortcuts"));
    }

    #[test]
    fn category_tree_keeps_other_branches_collapsed_until_opened() {
        let mut app = App::test_new();
        app.settings_category_selected = 2;
        app.settings_category_collapsed[2] = false;

        let rows = app.settings_category_visual_rows();
        assert!(rows.contains(&(2, false, "Workbench")));
        assert!(rows.contains(&(2, true, "Appearance")));
        assert!(!rows.iter().any(|&(idx, child, _)| idx == 1 && child));
    }

    // ── settings_category_for_id ─────────────────────────────────────

    #[test]
    fn category_editor_settings() {
        assert_eq!(App::settings_category_for_id("tab_size"), 1);
        assert_eq!(App::settings_category_for_id("use_tabs"), 1);
        assert_eq!(App::settings_category_for_id("word_wrap"), 1);
        assert_eq!(App::settings_category_for_id("whitespace"), 1);
        assert_eq!(App::settings_category_for_id("read_only"), 1);
        assert_eq!(App::settings_category_for_id("hover_enabled"), 1);
        assert_eq!(App::settings_category_for_id("format_on_type"), 1);
    }

    #[test]
    fn category_features_settings() {
        assert_eq!(App::settings_category_for_id("indent_rainbow"), 3);
        assert_eq!(App::settings_category_for_id("color_preview"), 3);
        assert_eq!(App::settings_category_for_id("sticky_scroll"), 3);
        assert_eq!(App::settings_category_for_id("rulers"), 3);
        assert_eq!(App::settings_category_for_id("inlay_hints"), 3);
        assert_eq!(App::settings_category_for_id("semantic_highlighting"), 3);
        assert_eq!(App::settings_category_for_id("search_regex"), 3);
    }

    #[test]
    fn category_save_settings() {
        assert_eq!(App::settings_category_for_id("trim_trailing"), 4);
        assert_eq!(App::settings_category_for_id("format_on_save"), 1);
        assert_eq!(App::settings_category_for_id("cursor_style"), 1);
        assert_eq!(App::settings_category_for_id("auto_save_mode"), 4);
        assert_eq!(App::settings_category_for_id("cursor_surrounding_lines"), 1);
    }

    #[test]
    fn category_keyboard_shortcuts() {
        assert_eq!(App::settings_category_for_id("kb_copy"), 5);
        assert_eq!(App::settings_category_for_id("heading_shortcuts"), 5);
        assert_eq!(App::settings_category_for_id("heading_kb_editor"), 5);
        assert_eq!(App::settings_category_for_id("shortcut_ro_ctrl_c"), 5);
    }

    #[test]
    fn shortcut_filter_combines_group_and_command_names() {
        let mut app = App::test_new();
        app.rebuild_keybinding_settings_cache();
        let items = app.settings_items();
        for (query, expected) in [
            (
                "code assistance format",
                vec!["format_document", "format_selection"],
            ),
            ("FOLDING level 9", vec!["fold_level_9"]),
            ("terminal", vec!["new_terminal", "toggle_terminal"]),
            ("Terminal new", vec!["new_terminal"]),
            ("terminalFocus new", vec!["new_file"]),
        ] {
            app.shortcut_filter.query = query.into();
            let matches = app
                .settings_filtered_indices_with_items(
                    crate::ui_settings_shortcuts::CATEGORY,
                    &items,
                )
                .into_iter()
                .map(|index| {
                    let binding =
                        crate::ui_settings_shortcuts::binding_index(&items[index].2).unwrap();
                    app.keybindings[binding].id
                })
                .collect::<Vec<_>>();
            assert_eq!(matches, expected, "{query}");
        }
    }

    #[test]
    fn category_workbench_is_default() {
        assert_eq!(App::settings_category_for_id("theme"), 2);
        assert_eq!(App::settings_category_for_id("explorer"), 2);
        assert_eq!(App::settings_category_for_id("minimap"), 1);
    }

    #[test]
    fn category_heading_editor_is_editor() {
        assert_eq!(App::settings_category_for_id("heading_editor"), 1);
    }

    #[test]
    fn category_heading_features_is_features() {
        assert_eq!(App::settings_category_for_id("heading_features"), 3);
    }

    // ── setting_field_kind ───────────────────────────────────────────

    #[test]
    fn field_kind_headings() {
        assert_eq!(App::setting_field_kind("heading_editor"), "heading");
        assert_eq!(App::setting_field_kind("heading_features"), "heading");
        assert_eq!(App::setting_field_kind("heading_shortcuts"), "heading");
    }

    #[test]
    fn field_kind_numbers() {
        assert_eq!(App::setting_field_kind("tab_size"), "number");
        assert_eq!(App::setting_field_kind("minimap_width"), "number");
        assert_eq!(App::setting_field_kind("panel_height"), "number");
        assert_eq!(App::setting_field_kind("auto_save_delay"), "number");
        assert_eq!(App::setting_field_kind("scroll_speed"), "number");
        assert_eq!(App::setting_field_kind("sticky_scroll_max"), "number");
        assert_eq!(
            App::setting_field_kind("max_global_search_results"),
            "number"
        );
        assert_eq!(
            App::setting_field_kind("cursor_surrounding_lines"),
            "number"
        );
        assert_eq!(App::setting_field_kind("large_file_threshold_mb"), "number");
        assert_eq!(
            App::setting_field_kind("large_file_analysis_timeout_ms"),
            "number"
        );
    }

    #[test]
    fn field_kind_dropdowns() {
        assert_eq!(App::setting_field_kind("theme"), "dropdown");
        assert_eq!(App::setting_field_kind("sidebar_pos"), "dropdown");
        assert_eq!(App::setting_field_kind("rulers"), "dropdown");
        assert_eq!(App::setting_field_kind("cursor_style"), "dropdown");
        assert_eq!(App::setting_field_kind("auto_save_mode"), "dropdown");
        assert_eq!(App::setting_field_kind("whitespace"), "dropdown");
    }

    #[test]
    fn field_kind_checkboxes() {
        assert_eq!(App::setting_field_kind("use_tabs"), "checkbox");
        assert_eq!(App::setting_field_kind("word_wrap"), "checkbox");
        assert_eq!(App::setting_field_kind("minimap"), "checkbox");
        assert_eq!(App::setting_field_kind("zen"), "checkbox");
        assert_eq!(App::setting_field_kind("quick_suggestions"), "checkbox");
        assert_eq!(App::setting_field_kind("inlay_hints"), "checkbox");
        assert_eq!(App::setting_field_kind("search_regex"), "checkbox");
    }

    #[test]
    fn field_kind_keyboard_bindings_are_text() {
        assert_eq!(App::setting_field_kind("kb_copy"), "shortcut");
        assert_eq!(App::setting_field_kind("kb_paste"), "shortcut");
    }

    #[test]
    fn field_kind_unknown_is_text() {
        assert_eq!(App::setting_field_kind("nonexistent_setting"), "text");
    }

    #[test]
    fn every_editable_setting_has_a_persistence_target() {
        let app = App::test_new();
        for (_, _, id) in app.settings_items() {
            if id.starts_with("heading_") || id.starts_with("shortcut_ro_") {
                continue;
            }
            assert!(
                App::setting_json_key(&id).is_some()
                    || crate::app_vtcomplete_settings::field(&id).is_some(),
                "setting {id} has no general or project-completion persistence target"
            );
        }
    }

    #[test]
    fn source_labels_explain_inheritance_for_each_scope() {
        let mut app = App::test_new();
        assert_eq!(app.setting_source_label("tab_size"), "Default");
        app.settings_global.tab_size = Some(2);
        assert_eq!(app.setting_source_label("tab_size"), "Global");
        app.settings_scope = crate::settings::SettingsScope::Workspace;
        assert_eq!(app.setting_source_label("tab_size"), "Inherited · Global");
        app.settings_workspace.tab_size = Some(8);
        assert_eq!(app.setting_source_label("tab_size"), "Folder");
    }

    // ── setting_description ──────────────────────────────────────────

    #[test]
    fn description_tab_size_nonempty() {
        let desc = App::setting_description("tab_size");
        assert!(!desc.is_empty());
        assert!(desc.contains("tab"));
    }

    #[test]
    fn description_theme_nonempty() {
        let desc = App::setting_description("theme");
        assert!(!desc.is_empty());
        assert!(desc.contains("theme"));
    }

    #[test]
    fn description_keyboard_binding_is_empty() {
        assert_eq!(App::setting_description("kb_copy"), "");
        assert_eq!(App::setting_description("kb_paste"), "");
    }

    #[test]
    fn description_shortcut_ro_is_empty() {
        assert_eq!(App::setting_description("shortcut_ro_ctrl_c"), "");
    }

    #[test]
    fn description_unknown_is_empty() {
        assert_eq!(App::setting_description("nonexistent"), "");
    }

    #[test]
    fn description_all_known_settings_consistent() {
        let known = [
            "tab_size",
            "use_tabs",
            "word_wrap",
            "theme",
            "explorer",
            "minimap",
            "line_numbers",
            "panel",
            "zen",
            "trim_trailing",
            "cursor_style",
            "auto_save_mode",
        ];
        for id in &known {
            let desc = App::setting_description(id);
            assert!(!desc.is_empty(), "setting {id} should have a description");
        }
    }

    #[test]
    fn expanded_settings_are_present_and_documented() {
        let app = App::test_new();
        let items = app.settings_items();
        let ids: Vec<&str> = items.iter().map(|(_, _, id)| id.as_str()).collect();
        let expected = [
            "quick_suggestions",
            "hover_enabled",
            "format_on_type",
            "activity_bar",
            "inlay_hints",
            "code_lens",
            "semantic_highlighting",
            "screencast_mode",
            "search_case_sensitive",
            "search_whole_word",
            "search_regex",
            "search_preserve_case",
            "cursor_surrounding_lines",
            "global_search_case_sensitive",
            "global_search_whole_word",
            "global_search_regex",
            "global_search_preserve_case",
        ];
        for id in expected {
            assert!(ids.contains(&id), "missing settings item {id}");
            assert!(
                !App::setting_description(id).is_empty(),
                "missing description for {id}"
            );
        }
    }

    #[test]
    fn settings_search_ignores_the_selected_category() {
        let mut app = App::test_new();
        app.settings_category_selected = 2; // Workbench
        app.settings_editor_search = "format on save".into();

        let items = app.settings_items();
        let ids = app
            .settings_filtered_indices_for_category(app.settings_category_selected)
            .into_iter()
            .map(|idx| items[idx].2.as_str())
            .collect::<Vec<_>>();

        assert!(ids.contains(&"format_on_save"));
        assert_eq!(App::settings_category_for_id("format_on_save"), 1);
    }

    #[test]
    fn clearing_settings_search_restores_category_filtering() {
        let mut app = App::test_new();
        app.settings_category_selected = 2; // Workbench
        app.settings_editor_search.clear();

        let items = app.settings_items();
        let ids = app
            .settings_filtered_indices_for_category(app.settings_category_selected)
            .into_iter()
            .map(|idx| items[idx].2.as_str())
            .collect::<Vec<_>>();

        assert!(!ids.contains(&"format_on_save"));
        assert!(ids.contains(&"theme"));
    }

    // ── wrap_setting_text_for_width ──────────────────────────────────

    #[test]
    fn wrap_empty_string() {
        let result = App::wrap_setting_text_for_width("", 40);
        assert_eq!(result, vec![""]);
    }

    #[test]
    fn wrap_short_text_fits() {
        let result = App::wrap_setting_text_for_width("hello world", 40);
        assert_eq!(result, vec!["hello world"]);
    }

    #[test]
    fn wrap_exact_width() {
        let result = App::wrap_setting_text_for_width("hello", 5);
        assert_eq!(result, vec!["hello"]);
    }

    #[test]
    fn wrap_splits_at_word_boundary() {
        let result = App::wrap_setting_text_for_width("hello world", 6);
        assert_eq!(result, vec!["hello", "world"]);
    }

    #[test]
    fn wrap_long_word_chunked() {
        let result = App::wrap_setting_text_for_width("abcdefghij", 3);
        assert_eq!(result, vec!["abc", "def", "ghi", "j"]);
    }

    #[test]
    fn wrap_mixed_short_and_long() {
        let result = App::wrap_setting_text_for_width("hi abcdef", 4);
        assert_eq!(result, vec!["hi", "abcd", "ef"]);
    }

    #[test]
    fn wrap_width_one() {
        let result = App::wrap_setting_text_for_width("ab cd", 1);
        assert_eq!(result, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn wrap_multiple_spaces_collapsed() {
        let result = App::wrap_setting_text_for_width("a   b   c", 40);
        assert_eq!(result, vec!["a b c"]);
    }

    #[test]
    fn wrap_realistic_description() {
        let desc = "Number of spaces a tab character visually uses in the editor.";
        let result = App::wrap_setting_text_for_width(desc, 30);
        assert!(result.len() >= 2);
        for line in &result {
            assert!(line.chars().count() <= 30, "line too long: {line}");
        }
    }

    // ── setting_description_lines ────────────────────────────────────

    #[test]
    fn description_lines_with_desc() {
        let lines = App::setting_description_lines("Tab Size", "tab_size", 80);
        assert!(!lines.is_empty());
        let joined = lines.join(" ");
        assert!(joined.contains("Tab Size"));
        assert!(joined.contains("Number of spaces"));
    }

    #[test]
    fn description_lines_without_desc() {
        let lines = App::setting_description_lines("Ctrl+C", "kb_copy", 80);
        assert_eq!(lines, vec!["Ctrl+C"]);
    }

    #[test]
    fn description_lines_wraps_narrow() {
        let lines = App::setting_description_lines("Tab Size", "tab_size", 20);
        assert!(lines.len() > 1, "should wrap at narrow width");
    }

    // ── setting_visual_height ────────────────────────────────────────

    #[test]
    fn visual_height_heading_minimum_one() {
        let h = App::setting_visual_height("Editor", "heading_editor", 80);
        assert!(h >= 1);
    }

    #[test]
    fn visual_height_regular_includes_input_row() {
        let h = App::setting_visual_height("Tab Size", "tab_size", 80);
        let desc_lines = App::setting_description_lines("Tab Size", "tab_size", 80).len();
        assert_eq!(h, desc_lines + 2); // input directly below, then a one-row gap
    }

    #[test]
    fn visual_height_narrow_keeps_wrapped_description_and_input() {
        let narrow = App::setting_visual_height("Tab Size", "tab_size", 20);
        let lines = App::setting_description_lines("Tab Size", "tab_size", 20);
        assert_eq!(
            narrow,
            lines.len() + 2,
            "input and compact spacing follow the description"
        );
    }
}
