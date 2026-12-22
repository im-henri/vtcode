use crossterm::event::{KeyCode, KeyModifiers};

use crate::app::{ActivePane, App};
use crate::input;
use crate::input_dialogs;
use crate::input_keyboard_dialogs;
use crate::input_pickers;
use crate::text_input::TextInputId;

#[cfg(test)]
#[path = "tab_navigation_tests.rs"]
mod tab_navigation_tests;

fn start_shortcut_chord(app: &mut App, stroke: crate::app_shortcuts::Stroke) {
    app.chord_pending = true;
    app.shortcut_chord_prefix = Some(stroke);
    app.chord_start = std::time::Instant::now();
    app.notify(format!(
        "{} …",
        crate::app_shortcuts::display_stroke(stroke.0, stroke.1)
    ));
}

/// Handle a keyboard event. Returns `true` when the application should exit.
pub(crate) fn handle_keyboard_event(app: &mut App, key: crossterm::event::KeyEvent) -> bool {
    // Real keys went to the trusted dialog already. Anything that gets here
    // is replayed, and a recorded Enter must not approve a request.
    if app.service_prompt.is_some() {
        return false;
    }
    app.update_link_hover_key(key);
    if matches!(key.code, KeyCode::Modifier(_))
        || key.kind == crossterm::event::KeyEventKind::Release
    {
        return false;
    }
    app.cancel_remote_terminal_location();
    if app.custom_exit_remaining > 0 {
        return false;
    }
    if key.code == KeyCode::Esc && app.paste_in_progress() {
        app.cancel_pending_paste();
        return false;
    }
    if app.minimap_resize.cancel() && key.code == KeyCode::Esc {
        return false;
    }
    app.copy_animation.clear();
    app.dismiss_lsp_hover();
    if crate::ui_inline_blame::copy_key(app, key) {
        return false;
    }
    app.inline_blame_hover = None;
    app.search_bar_layout.resizing = false;
    app.cancel_extension_pointer_capture();
    app.record_navigation();
    let search_edit = app.global_search_edit_snapshot();
    let quit = handle_keyboard_event_inner(app, key);
    app.refresh_global_search_after_edit(search_edit);
    app.finish_navigation();
    quit
}

pub(crate) fn handle_keyboard_event_inner(app: &mut App, key: crossterm::event::KeyEvent) -> bool {
    // Vim mode: hjkl and q in menus that read keys before the Vim layer.
    let key = crate::vim::app_host::menu_key(app, key);
    if app.handle_text_input_context_menu_key(key) {
        return false;
    }
    if crate::ui_workspaces::handle_key(app, key) {
        return false;
    }
    if app.handle_shortcut_editor_key(key) {
        return false;
    }
    if crate::ui_comment_peek::handle_key(app, key) {
        return false;
    }
    // The visible read-only preview owns clipboard and editing shortcuts
    // before workbench bindings can reach the obscured editor or Explorer.
    if app.hunk_popup_active
        && (app.hunk_peek.is_some() || app.hunk_preview_feedback.is_some())
        && crate::ui_modal::active(app).is_none()
    {
        crate::ui_hunk_peek::handle_key(app, key);
        return false;
    }
    if crate::ui_desks::handle_key(app, key) {
        return false;
    }
    app.sync_text_input_sessions();
    if let Some(quit) = crate::ui_modal::handle_key(app, key) {
        return quit;
    }
    if let Some(quit) = input_dialogs::handle_change_dir_key(app, key) {
        return quit;
    }
    if crate::app_terminal_find::key(app, key) {
        return false;
    }
    if app.sc_context_active {
        let count = app.source_control_context_menu_items().len();
        match key.code {
            KeyCode::Esc => {
                app.sc_context_active = false;
                app.sc_context_targets.clear();
            }
            KeyCode::Up => app.sc_context_selected = app.sc_context_selected.saturating_sub(1),
            KeyCode::Down => {
                app.sc_context_selected = (app.sc_context_selected + 1).min(count.saturating_sub(1))
            }
            KeyCode::Enter => app.execute_source_control_context(app.sc_context_selected),
            _ => {}
        }
        return false;
    }
    if crate::ui_status::handle_key(app, key) {
        return false;
    }
    if crate::ui_performance_details::handle_key(app, key) {
        return false;
    }
    if handle_tab_navigation_shortcut(app, key) {
        return false;
    }
    // Vim mode: `:` and the command line before Commit Details, which
    // otherwise reads every character.
    if let Some(quit) = crate::vim::app_host::early_key(app, key) {
        return quit;
    }
    if let Some(quit) = input_keyboard_dialogs::handle_commit_details_key(app, key) {
        return quit;
    }
    if crate::ui_quick_picker::active(app) == Some(crate::ui_quick_picker::Kind::OpenWith) {
        return input_keyboard_dialogs::handle_binary_open_prompt_key(app, key).unwrap_or(false);
    }
    if crate::ui_quick_picker::active(app) == Some(crate::ui_quick_picker::Kind::Branches) {
        if key.kind != crossterm::event::KeyEventKind::Repeat || key.code != KeyCode::Enter {
            input_pickers::handle_git_branch_picker_key(app, key.code, key.modifiers);
        }
        return false;
    }
    // Exit confirmation dialog
    if let Some(quit) = input_dialogs::handle_exit_confirm_key(app, key) {
        return quit;
    }

    // Tab context menu
    if let Some(quit) = input_dialogs::handle_tab_context_key(app, key) {
        return quit;
    }

    // Menu bar navigation
    if let Some(quit) = input_dialogs::handle_menu_key(app, key) {
        return quit;
    }
    if crate::ui_review_mode::inspector_key(app, key) {
        return false;
    }

    // Source control commit message input (sidebar mode)
    if let Some(quit) = input_keyboard_dialogs::handle_commit_input_key(app, key) {
        return quit;
    }

    // Let Settings fields consume text before configurable workbench shortcuts.
    if app.settings_editor_has_focus()
        && (app.settings_value_editing
            || (app.shortcut_filter_focused()
                && key.modifiers.difference(KeyModifiers::SHIFT).is_empty())
            || (crate::ui_settings_shortcuts::page_active(app)
                && key.modifiers == KeyModifiers::CONTROL
                && matches!(key.code, KeyCode::Char('f' | 'F'))))
        && let Some(quit) = input_dialogs::handle_settings_editor_key(app, key)
    {
        return quit;
    }

    // Resolve a pending chord before its second key can be consumed as a
    // standalone editing or workbench shortcut (for example Ctrl+C or Ctrl+W).
    if app.chord_pending {
        app.chord_pending = false;
        let command = app
            .shortcut_chord_prefix
            .take()
            .and_then(|prefix| app.resolve_shortcut(prefix, Some((key.modifiers, key.code))))
            .map(|binding| binding.id);
        if let Some(command) = command {
            dispatch_shortcut(app, command);
        } else {
            app.notify("Chord cancelled");
        }
        return false;
    }

    // The buttons shown in place of a large file, which has no text to edit.
    if crate::large_file_open::handle_key(app, key) {
        return false;
    }

    // Native Vim mode owns the focused editor's keys (and adds Vim-style
    // navigation to sidebars, lists and terminals) before workbench shortcuts.
    if let Some(quit) = crate::vim::app_host::handle_key(app, key) {
        return quit;
    }

    let stroke = (key.modifiers, key.code);
    let context = crate::shortcut_context::Context::new(app);
    let shell_focus = context.shell_focus();
    let shell_input_focus = context.shell_input_has_focus();
    let resolved = app.resolve_shortcut(stroke, None).map(|binding| {
        (
            binding.id,
            binding.chord.is_some(),
            binding.when.is_some(),
            binding.uses_native_handler(),
        )
    });
    if let Some((command, chord, explicit_context, _)) = resolved
        && (shell_input_focus
            || explicit_context
            || matches!(command, "navigate_back" | "navigate_forward"))
    {
        if !shell_focus && app.route_custom_editor_shortcut(key.code, key.modifiers) {
            return false;
        }
        if chord {
            start_shortcut_chord(app, stroke);
        } else {
            dispatch_shortcut(app, command);
        }
        return false;
    }
    if app.focused_terminal_index().is_none() && crate::ui_remote_targets::connection_key(app, key)
    {
        return false;
    }
    if crate::ui_logs::key(app, key) {
        return false;
    }

    // Focused text fields own editing shortcuts. This must precede the
    // configurable workbench dispatcher, which otherwise sends Ctrl+X/C/V/A
    // to the code editor even when a search or settings field has focus.
    if app.handle_chat_key(key) {
        return false;
    }
    if crate::ui_explorer_find::handle_key(app, key) {
        return false;
    }
    if app.handle_focused_text_input_shortcut(key.code, key.modifiers) {
        return false;
    }
    if !shell_focus && crate::ui_remote_targets::form_key(app, key) {
        return false;
    }
    if crate::ui_remote_targets::handle_shortcut(app, key) {
        return false;
    }

    if !shell_focus {
        // AltGr handling (Ctrl+Alt on Windows = AltGr)
        // When both Ctrl and Alt are pressed with a printable char, treat as text input
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::ALT)
            && !key.modifiers.contains(KeyModifiers::SHIFT)
            && resolved.is_none()
        {
            if let KeyCode::Char(c) = key.code {
                if app.active_pane == ActivePane::Editor {
                    // Strip the synthetic Ctrl+Alt modifiers and use the normal
                    // editor text path so undo, highlighting, LSP, and an open
                    // (unfocused) Find widget all observe the edit.
                    input::handle_editor_key(app, KeyCode::Char(c), KeyModifiers::empty());
                }
                return false;
            }
        }

        // Configurable keybinding dispatch
        if app.route_custom_editor_shortcut(key.code, key.modifiers) {
            return false;
        }
        let legacy_reassigned = (!key.modifiers.is_empty() || matches!(key.code, KeyCode::F(_)))
            && app.shortcut_default_overridden(stroke);
        if let Some((command, chord, _, native)) = resolved {
            if chord {
                start_shortcut_chord(app, stroke);
                return false;
            }
            if !native || legacy_reassigned {
                dispatch_shortcut(app, command);
                return false;
            }
        }
        if legacy_reassigned {
            return false;
        }

        // Global keybindings (Ctrl+*)
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && (key.code == KeyCode::Char('P') || key.code == KeyCode::Char('p'))
        {
            app.open_palette();
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && (key.code == KeyCode::Char('G') || key.code == KeyCode::Char('g'))
        {
            app.execute_palette_command("source_control");
            app.terminal_panel_focused = false;
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && (key.code == KeyCode::Char('X') || key.code == KeyCode::Char('x'))
        {
            app.execute_palette_command("extensions");
            app.terminal_panel_focused = false;
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && (key.code == KeyCode::Char('F') || key.code == KeyCode::Char('f'))
        {
            // Ctrl+Shift+F: focus global search
            if !app.detached_chrome_command("global_search") {
                app.focus_global_search();
            }
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && (key.code == KeyCode::Char('M') || key.code == KeyCode::Char('m'))
        {
            // Ctrl+Shift+M: toggle Problems panel
            if !app.detached_chrome_command("toggle_problems") {
                crate::ui_panels::toggle_problems(app);
            }
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && (key.code == KeyCode::Char('S') || key.code == KeyCode::Char('s'))
        {
            // Match VS Code: Ctrl+Shift+S opens Save As. Save All is Ctrl+K, S.
            app.execute_palette_command("save_as");
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.modifiers.contains(KeyModifiers::SHIFT)
            && (key.code == KeyCode::Char('O') || key.code == KeyCode::Char('o'))
        {
            // Ctrl+Shift+O: go to symbol in file
            app.symbol_list_workspace = false;
            app.symbol_list_active = true;
            app.symbol_list_query.clear();
            app.symbol_list_cursor = 0;
            app.symbol_list_selection_anchor = None;
            app.build_symbol_list();
            return false;
        }
        // Shift+Alt+F: format document
        if key.modifiers.contains(KeyModifiers::SHIFT)
            && key.modifiers.contains(KeyModifiers::ALT)
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && (key.code == KeyCode::Char('F') || key.code == KeyCode::Char('f'))
        {
            app.execute_palette_command("format_document");
            return false;
        }
        // F2: Rename symbol
        if app.active_pane == ActivePane::Editor
            && key.code == KeyCode::F(2)
            && key.modifiers.is_empty()
        {
            app.execute_palette_command("rename_symbol");
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('q') => {
                    app.exit_confirm_active = true;
                    return false;
                }
                KeyCode::Char('s') => {
                    app.save_current_file();
                    return false;
                }
                KeyCode::Char('b') => {
                    if !app.detached_chrome_command("toggle_explorer") {
                        app.toggle_explorer();
                    }
                    return false;
                }
                KeyCode::Char('w') => {
                    app.close_tab(app.active_tab);
                    return false;
                }
                KeyCode::Char('f') => {
                    if app.editor().is_none() {
                        return false;
                    }
                    if !app.search_active {
                        app.search_pre_cursor = app
                            .editor()
                            .map(|e| (e.cursor_line, e.cursor_col, e.scroll_offset));
                    }
                    app.search_active = true;
                    app.focus_text_input(TextInputId::SearchFind);
                    app.replace_mode = false;
                    app.search_focus_replace = false;
                    if let Some(sel) = app.diff_selected_search_text() {
                        app.search_query = sel;
                        app.update_search();
                    } else if let Some(ed) = app.editor() {
                        if let Some((sl, sc, el, ec)) = ed.selection_range() {
                            if sl != el {
                                // Multi-line selection: enable search-in-selection
                                app.search_in_selection = true;
                                app.search_selection_range = Some((sl, sc, el, ec));
                            } else if let Some(sel) = ed.selected_text() {
                                // Single-line selection: pre-fill search query
                                if !sel.is_empty() {
                                    app.search_query = sel;
                                    app.update_search();
                                }
                            }
                        }
                    }
                    app.search_cursor = app.search_query.len();
                    app.search_selection_anchor = (!app.search_query.is_empty()).then_some(0);
                    return false;
                }
                KeyCode::Char('h') => {
                    if app.editor().is_none() {
                        return false;
                    }
                    if !app.search_active {
                        app.search_pre_cursor = app
                            .editor()
                            .map(|e| (e.cursor_line, e.cursor_col, e.scroll_offset));
                    }
                    // Pre-fill search query with single-line selection
                    if let Some(ed) = app.editor() {
                        if let Some(sel) = ed.selected_search_text() {
                            app.search_query = sel;
                        }
                    }
                    app.search_active = true;
                    app.focus_text_input(TextInputId::SearchFind);
                    app.replace_mode = true;
                    app.search_focus_replace = false;
                    app.search_cursor = app.search_query.len();
                    app.search_selection_anchor = (!app.search_query.is_empty()).then_some(0);
                    app.replace_cursor = app.replace_query.len();
                    app.replace_selection_anchor = None;
                    if !app.search_query.is_empty() {
                        app.update_search();
                    }
                    return false;
                }
                KeyCode::Char('p') => {
                    app.clear_drag_states();
                    app.quick_open_active = true;
                    app.quick_open_query.clear();
                    app.quick_open_cursor = 0;
                    app.quick_open_selection_anchor = None;
                    app.update_quick_open();
                    return false;
                }
                KeyCode::Char('g') => {
                    app.open_goto_line();
                    return false;
                }
                KeyCode::Char('z' | 'Z') => {
                    let redo_requested = key.modifiers.contains(KeyModifiers::SHIFT)
                        || key.code == KeyCode::Char('Z');
                    if redo_requested {
                        if let Some(ed) = app.editor_mut_writable() {
                            ed.redo();
                        }
                        if !app.search_query.is_empty() {
                            app.update_search();
                        }
                    } else {
                        if let Some(ed) = app.editor_mut_writable() {
                            ed.undo();
                        }
                        if !app.search_query.is_empty() {
                            app.update_search();
                        }
                    }
                    return false;
                }
                KeyCode::Char('u') => {
                    // Ctrl+U: Cursor undo (undo last cursor position change)
                    if let Some(ed) = app.editor_mut() {
                        ed.cursor_undo();
                    }
                    return false;
                }
                KeyCode::Char('y') => {
                    if let Some(ed) = app.editor_mut_writable() {
                        ed.redo();
                    }
                    if !app.search_query.is_empty() {
                        app.update_search();
                    }
                    return false;
                }
                KeyCode::Char('d' | 'D') => {
                    if key.modifiers.contains(KeyModifiers::SHIFT) {
                        // Ctrl+Shift+D: duplicate line
                        if let Some(ed) = app.editor_mut_writable() {
                            ed.duplicate_line();
                        }
                    } else {
                        // Ctrl+D: select next occurrence
                        if let Some(ed) = app.editor_mut() {
                            ed.select_next_occurrence();
                        }
                    }
                    return false;
                }
                KeyCode::Char('/') => {
                    if key.modifiers.contains(KeyModifiers::SHIFT) {
                        // Ctrl+Shift+/: Toggle block comment
                        if let Some(ed) = app.editor_mut_writable() {
                            ed.toggle_block_comment();
                        }
                    } else if let Some(ed) = app.editor_mut_writable() {
                        ed.toggle_line_comment();
                    }
                    return false;
                }
                KeyCode::Char(']') => {
                    if key.modifiers.contains(KeyModifiers::SHIFT) {
                        app.execute_palette_command("unfold");
                    } else if let Some(ed) = app.editor_mut_writable() {
                        ed.indent_lines();
                    }
                    return false;
                }
                KeyCode::Char('[') => {
                    if key.modifiers.contains(KeyModifiers::SHIFT) {
                        app.execute_palette_command("fold");
                    } else if let Some(ed) = app.editor_mut_writable() {
                        ed.dedent_line();
                    }
                    return false;
                }
                KeyCode::Char('l' | 'L') => {
                    if key.modifiers.contains(KeyModifiers::SHIFT) {
                        if let Some(ed) = app.editor_mut() {
                            ed.select_all_occurrences();
                        }
                    } else if let Some(ed) = app.editor_mut() {
                        ed.select_line();
                    }
                    return false;
                }
                KeyCode::Char('j') => {
                    if let Some(ed) = app.editor_mut_writable() {
                        ed.join_lines();
                    }
                    return false;
                }
                KeyCode::Char('\\') => {
                    if key.modifiers.contains(KeyModifiers::SHIFT) {
                        // Ctrl+Shift+\: select to matching bracket
                        app.execute_palette_command("select_to_bracket");
                    } else {
                        // Ctrl+\: go to matching bracket
                        app.execute_palette_command("goto_bracket");
                    }
                    return false;
                }
                KeyCode::Char('.') => {
                    // Ctrl+.: code actions / quick fixes
                    if !app.lsp_manager.clients.is_empty() {
                        if let Some(ed) = app.editor() {
                            {
                                if let Some(fp) = ed.file_path.as_ref() {
                                    let fp = fp.clone();
                                    let line = ed.cursor_line as u32;
                                    let col = crate::lsp_positions::to_utf16(
                                        &ed.rope,
                                        ed.cursor_line,
                                        ed.cursor_col,
                                    );
                                    // Collect diagnostics at cursor position for context
                                    let diags = app.lsp_manager.code_action_diagnostics(&fp, line);
                                    app.lsp_code_action_active = app
                                        .lsp_manager
                                        .request_code_action(&crate::lsp::CodeActionParams {
                                            path: &fp,
                                            start_line: line,
                                            start_col: col,
                                            end_line: line,
                                            end_col: col,
                                            diagnostics: diags,
                                        });
                                    if app.lsp_code_action_active {
                                        app.lsp_code_action_selected = 0;
                                    }
                                }
                            }
                        }
                    }
                    return false;
                }
                KeyCode::Char('n') => {
                    app.new_file();
                    return false;
                }
                KeyCode::Char('o') => {
                    // Ctrl+O: open folder / change directory
                    crate::ui_workspaces::open_folder(app);
                    return false;
                }
                _ => {}
            }
        }
    }

    // Explorer context menu
    if app.explorer_context_active {
        match key.code {
            KeyCode::Esc => {
                app.explorer_context_active = false;
                app.explorer_context_inner = None;
                app.explorer_context_scrollbar_drag = None;
            }
            KeyCode::Up => {
                let items = app.explorer_context_menu_items();
                if let Some(index) = (0..app.explorer_context_selected.min(items.len()))
                    .rev()
                    .find(|&index| items[index] != "─")
                {
                    app.explorer_context_selected = index;
                }
            }
            KeyCode::Down => {
                let items = app.explorer_context_menu_items();
                if let Some(index) = (app.explorer_context_selected.saturating_add(1)..items.len())
                    .find(|&index| items[index] != "─")
                {
                    app.explorer_context_selected = index;
                }
            }
            KeyCode::Enter => {
                let idx = app.explorer_context_selected;
                app.execute_explorer_context(idx);
            }
            _ => {}
        }
        return false;
    }

    if app.hunk_popup_active {
        match key.code {
            KeyCode::Esc => app.close_hunk_popup(),
            KeyCode::Up => {
                if app.hunk_popup_selected > 0 {
                    app.hunk_popup_selected -= 1;
                }
            }
            KeyCode::Down => {
                let count = app.hunk_popup_items().len();
                if app.hunk_popup_selected + 1 < count {
                    app.hunk_popup_selected += 1;
                }
            }
            KeyCode::Enter => {
                let idx = app.hunk_popup_selected;
                app.execute_hunk_popup_action(idx);
            }
            _ => {}
        }
        return false;
    }

    // Rename dialog
    if let Some(quit) = input_keyboard_dialogs::handle_rename_key(app, key) {
        return quit;
    }

    // Save As dialog
    if let Some(quit) = input_keyboard_dialogs::handle_save_as_key(app, key) {
        return quit;
    }

    // Rename symbol dialog
    if let Some(quit) = input_keyboard_dialogs::handle_rename_symbol_key(app, key) {
        return quit;
    }

    // Context menu
    if app.context_menu_active {
        if input_pickers::handle_context_menu_key(app, key.code) {
            return true;
        }
        return false;
    }

    // Binary open prompt dialog
    if let Some(quit) = input_keyboard_dialogs::handle_binary_open_prompt_key(app, key) {
        return quit;
    }

    // Confirm close dialog
    if app.confirm_close_active {
        input_pickers::handle_confirm_close_key(app, key.code);
        return false;
    }

    // Explorer delete confirmation dialog
    if let Some(quit) = input_keyboard_dialogs::handle_confirm_delete_key(app, key) {
        return quit;
    }

    // Explorer drag-and-drop move confirmation dialog
    if let Some(quit) = input_keyboard_dialogs::handle_confirm_move_key(app, key) {
        return quit;
    }

    // Command palette
    if app.palette.active {
        if input_pickers::handle_palette_key(app, key.code, key.modifiers) {
            return true;
        }
        return false;
    }

    // A visible inline prediction owns Tab and Esc; the word popup is hidden behind it.
    if app.inline_ghost_visible() {
        match key.code {
            KeyCode::Tab if key.modifiers.is_empty() => {
                app.accept_inline(false);
                return false;
            }
            KeyCode::Esc => {
                app.dismiss_inline();
                return false;
            }
            KeyCode::Char(_) | KeyCode::Backspace => {}
            _ => app.dismiss_vtcomplete(),
        }
    }
    if key.code == KeyCode::Esc
        && (app.vtcomplete_active
            || app.vtcomplete_explicit
            || app.vtcomplete_cancel_token.is_some()
            || app.lsp_completion_active
            || app.lsp_signature_active)
    {
        app.dismiss_vtcomplete();
        app.lsp_completion_active = false;
        app.lsp_signature_active = false;
        app.dispatch_lsp_suggestions();
        return false;
    }

    if app.lsp_signature_active
        && key.modifiers == KeyModifiers::ALT
        && matches!(key.code, KeyCode::Char('[') | KeyCode::Char(']'))
    {
        if let Some(help) = app
            .lsp_manager
            .signature_help
            .as_mut()
            .filter(|help| !help.signatures.is_empty())
        {
            let count = help.signatures.len();
            help.active_signature = if key.code == KeyCode::Char('[') {
                (help.active_signature.min(count - 1) + count - 1) % count
            } else {
                (help.active_signature.min(count - 1) + 1) % count
            };
        }
        return false;
    }

    // LSP suggestions are displayed above local results, which can arrive later.
    // Route keys to the visible list first, retaining local results as a fallback.
    if crate::ui_lsp_completion::handle_key(app, key) {
        return false;
    }
    if crate::ui_lsp_completion::visible(app) {
        // A hidden local list must never accept a key intended for this popup.
        app.dismiss_vtcomplete();
    }
    if app.lsp_completion_active && !matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace) {
        app.lsp_completion_active = false;
    }

    if !app.vtcomplete_active
        && app.vtcomplete_explicit
        && !matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace)
    {
        app.dismiss_vtcomplete();
    }

    // A popup held back for a pending prediction is not on screen: keys
    // that would act on it act as if it were not there.
    if app.vtcomplete_active
        && app.inline_holds_popup()
        && matches!(
            key.code,
            KeyCode::Tab | KeyCode::Up | KeyCode::Down | KeyCode::Enter
        )
    {
        app.dismiss_vtcomplete();
    }
    // VTComplete popup
    if app.vtcomplete_active {
        match key.code {
            KeyCode::Up if key.modifiers.is_empty() => {
                if app.vtcomplete_selected > 0 {
                    app.vtcomplete_selected -= 1;
                }
                app.vtcomplete_navigated = true;
                return false;
            }
            KeyCode::Down if key.modifiers.is_empty() => {
                if app.vtcomplete_selected + 1 < app.vtcomplete_suggestions.len() {
                    app.vtcomplete_selected += 1;
                }
                app.vtcomplete_navigated = true;
                return false;
            }
            KeyCode::Tab if key.modifiers.is_empty() => {
                app.apply_vtcomplete();
                return false;
            }
            KeyCode::Enter
                if key.modifiers.is_empty()
                    && (app.vtcomplete_explicit || app.vtcomplete_navigated) =>
            {
                app.apply_vtcomplete();
                return false;
            }
            KeyCode::Char(c)
                if (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
                    && (c.is_alphanumeric() || c == '_' || c == '$') => {}
            KeyCode::Backspace if key.modifiers.is_empty() => {}
            _ => {
                // Close vtcomplete and let the key be handled normally.
                app.dismiss_vtcomplete();
            }
        }
    }

    // LSP code action menu
    if app.lsp_code_action_active && !app.lsp_manager.code_actions.is_empty() {
        match key.code {
            KeyCode::Up if key.modifiers.is_empty() => {
                if app.lsp_code_action_selected > 0 {
                    app.lsp_code_action_selected -= 1;
                }
                return false;
            }
            KeyCode::Down if key.modifiers.is_empty() => {
                let max = app.lsp_manager.code_actions.len().saturating_sub(1);
                if app.lsp_code_action_selected < max {
                    app.lsp_code_action_selected += 1;
                }
                return false;
            }
            KeyCode::Enter => {
                app.apply_lsp_code_action();
                return false;
            }
            KeyCode::Esc => {
                app.lsp_code_action_active = false;
                app.lsp_manager.code_actions.clear();
                return false;
            }
            _ => {
                app.lsp_code_action_active = false;
                app.lsp_manager.code_actions.clear();
            }
        }
    }

    // Call hierarchy dialog
    if app.call_hierarchy_active {
        match key.code {
            KeyCode::Up => {
                if app.call_hierarchy_selected > 0 {
                    app.call_hierarchy_selected -= 1;
                }
                return false;
            }
            KeyCode::Down => {
                let max = app.call_hierarchy_results.len().saturating_sub(1);
                if app.call_hierarchy_selected < max {
                    app.call_hierarchy_selected += 1;
                }
                return false;
            }
            KeyCode::Enter => {
                if let Some(entry) = app
                    .call_hierarchy_results
                    .get(app.call_hierarchy_selected)
                    .cloned()
                {
                    app.call_hierarchy_active = false;
                    app.push_nav_history();
                    app.open_file(&entry.file_path);
                    if let Some(ed) = app.editor_mut() {
                        ed.clear_selection();
                        ed.set_lsp_cursor(entry.line, entry.col as u32);
                        ed.center_cursor();
                    }
                }
                return false;
            }
            KeyCode::Esc => {
                app.call_hierarchy_active = false;
                return false;
            }
            _ => {
                app.call_hierarchy_active = false;
            }
        }
    }

    // Type hierarchy popup
    if app.type_hierarchy_active {
        match key.code {
            KeyCode::Up => {
                if app.type_hierarchy_selected > 0 {
                    app.type_hierarchy_selected -= 1;
                }
                return false;
            }
            KeyCode::Down => {
                let max = app.type_hierarchy_results.len().saturating_sub(1);
                if app.type_hierarchy_selected < max {
                    app.type_hierarchy_selected += 1;
                }
                return false;
            }
            KeyCode::Enter => {
                if let Some(entry) = app
                    .type_hierarchy_results
                    .get(app.type_hierarchy_selected)
                    .cloned()
                {
                    app.type_hierarchy_active = false;
                    app.push_nav_history();
                    app.open_file(&entry.file_path);
                    if let Some(ed) = app.editor_mut() {
                        ed.clear_selection();
                        ed.set_lsp_cursor(entry.line, entry.col as u32);
                        ed.center_cursor();
                    }
                }
                return false;
            }
            KeyCode::Esc => {
                app.type_hierarchy_active = false;
                return false;
            }
            _ => {
                app.type_hierarchy_active = false;
            }
        }
    }

    // LSP references popup
    if app.lsp_references_active && !app.lsp_manager.reference_locations.is_empty() {
        match key.code {
            KeyCode::Up => {
                if app.lsp_references_selected > 0 {
                    app.lsp_references_selected -= 1;
                }
                return false;
            }
            KeyCode::Down => {
                let max = app.lsp_manager.reference_locations.len().saturating_sub(1);
                if app.lsp_references_selected < max {
                    app.lsp_references_selected += 1;
                }
                return false;
            }
            KeyCode::Enter => {
                let loc = app.lsp_manager.reference_locations[app.lsp_references_selected].clone();
                app.lsp_references_active = false;
                if let Ok(path) = loc.uri.to_file_path() {
                    app.push_nav_history();
                    app.open_file(&path);
                    if let Some(ed) = app.editor_mut() {
                        ed.clear_selection();
                        ed.set_lsp_cursor(loc.range.start.line as usize, loc.range.start.character);
                        ed.center_cursor();
                    }
                }
                return false;
            }
            KeyCode::Esc => {
                app.lsp_references_active = false;
                app.lsp_manager.reference_locations.clear();
                return false;
            }
            _ => {
                app.lsp_references_active = false;
                app.lsp_manager.reference_locations.clear();
            }
        }
    }

    // Shortcuts reference
    if app.shortcuts_active {
        if key.code == KeyCode::Esc {
            app.shortcuts_active = false;
        }
        return false;
    }

    // Settings editor view
    if let Some(quit) = input_dialogs::handle_settings_editor_key(app, key) {
        return quit;
    }

    // Settings panel
    if let Some(quit) = input_dialogs::handle_settings_panel_key(app, key) {
        return quit;
    }

    // Search mode input
    if matches!(
        app.focused_text_input_id(),
        Some(TextInputId::SearchFind | TextInputId::SearchReplace)
    ) {
        input::handle_search_key(app, key.code, key.modifiers);
        return false;
    }

    // Quick open mode
    if app.quick_open_active {
        input_pickers::handle_quick_open_key(app, key.code, key.modifiers);
        return false;
    }

    // Go to line mode
    if app.goto_line_active {
        input_pickers::handle_goto_line_key(app, key.code, key.modifiers);
        return false;
    }

    // Global search mode
    if matches!(
        app.focused_text_input_id(),
        Some(TextInputId::GlobalSearch(_))
    ) {
        input::handle_global_search_key(app, key.code, key.modifiers);
        return false;
    }
    if !shell_focus && app.global_search_active && app.global_search_results_focused {
        input::handle_global_search_results_key(app, key.code, key.modifiers);
        return false;
    }

    // Symbol list mode
    if app.symbol_list_active {
        input_pickers::handle_symbol_list_key(app, key.code, key.modifiers);
        return false;
    }

    // Terminal keys are deliberately routed after modal inputs but before
    // editor input. The global-keybinding block above is skipped for shell
    // keys, so Ctrl+C/Ctrl+R/Ctrl+L/etc. behave like a real terminal.
    if let Some(result) = app.handle_terminal_tab_key(key) {
        return result;
    }
    if let Some(result) = app.handle_panel_terminal_key(key) {
        return result;
    }

    if crate::editor_blame::handle_key(app, key) {
        return false;
    }

    if crate::ui_extension_info::handle_key(app, key) {
        return false;
    }

    if app.active_pane == ActivePane::Editor
        && app.shortcut_default_overridden((key.modifiers, key.code))
    {
        return false;
    }
    if crate::ui_git_amend::handle_key(app, key) {
        return false;
    }
    if crate::vim::directory::key(app, key) {
        return false;
    }
    if crate::ui_folder_size::key(app, key) {
        return false;
    }
    match app.active_pane {
        ActivePane::Explorer => input::handle_explorer_key(app, key.code, key.modifiers),
        ActivePane::Editor if app.remote_target_tab_active() || app.folder_size_tab_active() => {}
        ActivePane::Editor => input::handle_editor_key(app, key.code, key.modifiers),
        ActivePane::Chat => {}
        ActivePane::Panel => {
            crate::ui_panels::handle_key(app, key.code);
        }
    }
    false
}

fn dispatch_shortcut(app: &mut App, cmd_id: &str) {
    let sidebar = crate::vim::app_host::sidebar_state(app);
    dispatch_shortcut_command(app, cmd_id);
    crate::vim::app_host::focus_revealed_sidebar(app, sidebar);
}

fn tab_shortcut_direction(command: &str) -> Option<bool> {
    match command {
        "next_tab" | "next_tab_page" => Some(false),
        "prev_tab" | "prev_tab_page" => Some(true),
        _ => None,
    }
}

/// The tab shortcuts also work in views that handle Tab themselves, such as
/// Agent Chat and the Source Control commit box. Resolve the binding normally
/// so user overrides and alternate-screen terminal forwarding still apply.
fn handle_tab_navigation_shortcut(app: &mut App, key: crossterm::event::KeyEvent) -> bool {
    use crate::vim::app_host;
    if key.modifiers.is_empty()
        || app.chord_pending
        || app.vim_bypass
        || app.vim.cmdline.is_some()
        || app.vim_terminal_prefix.is_some()
        || app.vim_window_prefix
        || app_host::owns_editor(app)
        || app_host::popup_open(app)
        || app.settings_editor_has_focus()
            && (app.settings_value_editing || app.settings_dropdown_open)
    {
        return false;
    }
    let Some(command) = app
        .resolve_shortcut((key.modifiers, key.code), None)
        .filter(|binding| binding.chord.is_none() && tab_shortcut_direction(binding.id).is_some())
        .map(|binding| binding.id)
    else {
        return false;
    };
    if !crate::shortcut_context::Context::new(app).shell_focus()
        && app.route_custom_editor_shortcut(key.code, key.modifiers)
    {
        return true;
    }
    dispatch_shortcut(app, command);
    true
}

fn dispatch_shortcut_command(app: &mut App, cmd_id: &str) {
    if app.detached_chrome_command(cmd_id) {
        return;
    }
    if app.route_explorer_edit_command(cmd_id) {
        return;
    }
    // End clipboard cycle on any keybinding that isn't clipboard_history
    if app.clipboard_cycle_active && cmd_id != "clipboard_history" {
        app.clipboard_cycle_active = false;
    }
    match cmd_id {
        "settings" if app.settings_editor_has_focus() => {
            app.close_tab(app.active_tab);
            app.settings_editor_active = false;
        }
        "quit" => {
            app.exit_confirm_active = true;
        }
        "save" => {
            app.save_current_file();
        }
        "toggle_explorer" => {
            app.toggle_explorer();
        }
        "show_explorer" => {
            app.show_explorer_view();
            app.active_pane = ActivePane::Explorer;
            app.terminal_panel_focused = false;
        }
        "toggle_terminal" => {
            app.toggle_terminal_sidebar();
        }
        "close_tab" => {
            if app.in_change_review() {
                app.exit_review_mode();
            } else {
                app.close_tab(app.active_tab);
            }
        }
        "palette" => {
            app.open_palette();
        }
        "go_to_line" => {
            app.execute_palette_command("goto_line");
        }
        "tab_close_saved" => app.close_saved_tabs(),
        "add_line_comment" => {
            if let Some(editor) = app.editor_mut_writable() {
                editor.add_line_comment();
            }
        }
        "remove_line_comment" => {
            if let Some(editor) = app.editor_mut_writable() {
                editor.remove_line_comment();
            }
        }
        "skip_occurrence" => {
            if let Some(editor) = app.editor_mut() {
                editor.skip_occurrence_select_next();
            }
        }
        "show_shortcuts" => {
            app.shortcuts_active = !app.shortcuts_active;
            app.shortcuts_scroll = 0;
        }

        "find_next" => {
            if !app.search_query.is_empty() {
                app.search_next();
            }
        }
        "find_prev" => {
            if !app.search_query.is_empty() {
                app.search_prev();
            }
        }
        "toggle_problems" => {
            crate::ui_panels::toggle_problems(app);
        }
        command if let Some(previous) = tab_shortcut_direction(command) => {
            if app.in_change_review() {
                app.step_review_file(if previous { -1 } else { 1 });
            } else {
                crate::vim::app_host::switch_tab(app, previous, 1);
            }
        }
        "clipboard_history" => {
            // Ctrl+Shift+V: cycle paste from clipboard history
            if app.diff_selection_owns_cursor() || app.editor().is_none_or(|ed| ed.read_only) {
                return;
            }
            if app.clipboard_history.is_empty() {
                app.notify("Clipboard history is empty");
            } else {
                if app.paste_in_progress() {
                    app.notify_warn("Wait for the current paste or cancel it first");
                    return;
                }
                let history_len = app.clipboard_history.len();
                if app.clipboard_cycle_active {
                    if let Some(ed) = app.editor_mut() {
                        ed.undo();
                    }
                    app.clipboard_cycle_index = (app.clipboard_cycle_index + 1) % history_len;
                } else {
                    app.clipboard_cycle_active = true;
                    app.clipboard_cycle_index = 0;
                }
                let real_idx = history_len - 1 - app.clipboard_cycle_index;
                if let Some(text) = app.clipboard_history.get(real_idx).cloned() {
                    app.paste_editor_text(text, true);
                }
            }
        }
        _ => {
            app.execute_palette_command(cmd_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

    fn completion_app() -> App {
        let mut app = App::test_new();
        let mut editor = crate::editor::Editor::test_with_text("mea");
        editor.set_cursor(0, 3);
        app.tabs = vec![crate::app::Tab::new_file(editor)];
        app.active_tab = 0;
        app.active_pane = ActivePane::Editor;
        app.vtcomplete_active = true;
        app.vtcomplete_suggestions = vec!["meadow".into(), "meanwhile".into()];
        app.lsp_completion_active = true;
        app.lsp_manager.completion_items = ["measurements", "meaning"]
            .into_iter()
            .map(|label| crate::lsp::LspCompletionItem {
                label: label.into(),
                insert_text: label.into(),
                detail: None,
                kind: Some(lsp_types::CompletionItemKind::VARIABLE),
                text_edit_range: None,
                additional_text_edits: vec![],
                is_snippet: false,
                original_item: None,
                documentation: None,
            })
            .collect();
        app
    }

    #[test]
    fn lsp_completion_keyboard_targets_the_visible_list_when_local_results_arrive() {
        for accept in [KeyCode::Enter, KeyCode::Tab] {
            let mut app = completion_app();
            handle_keyboard_event(&mut app, key(KeyCode::Down));
            assert_eq!(app.lsp_completion_selected, 1);
            assert_eq!(app.vtcomplete_selected, 0);
            assert_eq!(
                (
                    app.editor().unwrap().cursor_line,
                    app.editor().unwrap().cursor_col
                ),
                (0, 3)
            );
            let mut repeated = key(KeyCode::Down);
            repeated.kind = KeyEventKind::Repeat;
            handle_keyboard_event(&mut app, repeated);
            assert_eq!(
                app.lsp_completion_selected, 1,
                "selection stops at the last suggestion"
            );
            handle_keyboard_event(&mut app, key(KeyCode::Up));
            handle_keyboard_event(&mut app, key(KeyCode::Up));
            assert_eq!(app.lsp_completion_selected, 0);
            handle_keyboard_event(&mut app, key(KeyCode::Down));
            handle_keyboard_event(&mut app, key(accept));
            assert_eq!(app.editor().unwrap().rope.to_string(), "meaning");
            assert!(!app.lsp_completion_active);
            assert!(!app.vtcomplete_active);
        }
    }

    #[test]
    fn lsp_completion_navigation_scrolls_to_keep_the_selected_row_visible() {
        let mut app = completion_app();
        app.code_area = Some(ratatui::layout::Rect::new(0, 0, 100, 30));
        let item = app.lsp_manager.completion_items[0].clone();
        app.lsp_manager.completion_items = vec![item; 15];
        for _ in 0..12 {
            handle_keyboard_event(&mut app, key(KeyCode::Down));
        }
        assert_eq!(app.lsp_completion_selected, 12);
        let geometry = crate::ui_search_dialog::lsp_completion_popup_geometry(
            &mut app,
            ratatui::layout::Rect::new(0, 0, 100, 30),
        )
        .unwrap();
        assert_eq!(geometry.scroll, 3);
        assert_eq!(app.editor().unwrap().cursor_col, 3);
    }

    #[test]
    fn completion_escape_dismisses_both_providers_and_rejects_late_local_results() {
        let mut app = completion_app();
        let editor = app.editor().unwrap();
        let late_result = crate::background::BackgroundResult::VtComplete {
            generation: app.vtcomplete_generation,
            active_group: app.active_group,
            active_tab: app.active_tab,
            document_id: editor.navigation_id,
            cursor_line: editor.cursor_line,
            cursor_col: editor.cursor_col,
            content_version: editor.content_version,
            source_rope: editor.rope.clone(),
            source_identity: crate::completion_source::Source::new(
                editor.file_path.as_deref(),
                editor.language_name(),
            ),
            language: editor.language_name().into(),
            suggestions: vec!["meadow".into()],
            details: Vec::new(),
            work_outcome: crate::app_vtcomplete::VtCompleteWorkOutcome::Exact,
            deferred_candidates: 0,
        };
        handle_keyboard_event(&mut app, key(KeyCode::Esc));
        assert!(!app.lsp_completion_active);
        assert!(!app.vtcomplete_active);
        app.background.sender.send(late_result).unwrap();
        app.poll_background_results();
        assert!(
            !app.vtcomplete_active,
            "dismissed suggestions must not reopen on a late reply"
        );
    }

    #[test]
    fn local_completion_keeps_keyboard_control_while_lsp_has_no_results() {
        let mut app = completion_app();
        app.lsp_manager.completion_items.clear();
        handle_keyboard_event(&mut app, key(KeyCode::Down));
        assert_eq!(app.vtcomplete_selected, 1);
        handle_keyboard_event(&mut app, key(KeyCode::Enter));
        assert_eq!(app.editor().unwrap().rope.to_string(), "meanwhile");
    }

    #[test]
    fn automatic_local_suggestions_leave_enter_available_for_newlines() {
        let mut app = completion_app();
        app.lsp_completion_active = false;
        handle_keyboard_event(&mut app, key(KeyCode::Enter));
        assert_eq!(app.editor().unwrap().rope.to_string(), "mea\n");
        assert!(!app.vtcomplete_active);
    }

    #[test]
    fn tab_and_explicit_enter_accept_local_suggestions() {
        for code in [KeyCode::Tab, KeyCode::Enter] {
            let mut app = completion_app();
            app.lsp_completion_active = false;
            app.vtcomplete_explicit = code == KeyCode::Enter;
            handle_keyboard_event(&mut app, key(code));
            assert_eq!(app.editor().unwrap().rope.to_string(), "meadow");
            assert!(!app.vtcomplete_active);
        }
    }

    #[test]
    fn empty_explicit_results_exit_on_escape_or_cursor_navigation() {
        for code in [KeyCode::Esc, KeyCode::Left] {
            let mut app = completion_app();
            app.lsp_completion_active = false;
            app.vtcomplete_active = false;
            app.vtcomplete_suggestions.clear();
            app.vtcomplete_explicit = true;
            handle_keyboard_event(&mut app, key(code));
            assert!(!app.vtcomplete_explicit);
            assert!(app.vtcomplete_cancel_token.is_none());
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::empty(),
            kind: KeyEventKind::Press,
            state: KeyEventState::empty(),
        }
    }

    fn key_mod(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::empty(),
        }
    }

    #[test]
    fn visible_terminal_panel_does_not_steal_focus() {
        let mut app = App::test_new();
        app.terminals[0].dock = crate::app::TerminalDock::Right;
        app.show_terminal_sidebar = true;
        app.show_panel = true;
        app.panel_tab = 1;
        app.terminal_panel_focused = false;
        assert!(!crate::shortcut_context::Context::new(&app).shell_focus());

        app.terminal_panel_focused = true;
        assert!(crate::shortcut_context::Context::new(&app).shell_focus());
    }

    #[test]
    fn focused_terminal_owns_typing_and_shortcuts_while_settings_is_open() {
        use crate::app::TerminalDock;

        for dock in [TerminalDock::Right] {
            for field in ["search", "number", "keybinding"] {
                let mut app = App::test_new();
                app.open_settings_tab();
                app.settings_editor_search = "theme".into();
                app.settings_editor_search_cursor = 1;
                app.settings_editor_search_selection_anchor = Some(4);
                if field == "number" {
                    app.begin_numeric_setting_edit("tab_size", "4");
                } else if field == "keybinding" {
                    app.settings_kb_editing = true;
                }
                let mut pty = crate::terminal::TerminalEmulator::test_with_output(40, 20, "");
                let input = pty.test_capture_input();
                app.terminals[0].terminal_pty = Some(pty);
                app.terminals[0].dock = dock;
                app.show_terminal_sidebar = dock == TerminalDock::Right;
                app.show_panel = false;
                app.panel_tab = 1;
                app.terminal_panel_focused = true;

                assert!(crate::shortcut_context::Context::new(&app).shell_focus());
                assert!(app.focused_text_input_id().is_none());
                handle_keyboard_event(&mut app, key(KeyCode::Char('7')));
                handle_keyboard_event(&mut app, key_mod(KeyCode::Char('a'), KeyModifiers::CONTROL));

                assert_eq!(&*input.lock().unwrap(), b"7\x01", "{dock:?}: {field}");
                assert_eq!(app.settings_editor_search, "theme");
                assert_eq!(app.settings_editor_search_cursor, 1);
                assert_eq!(app.settings_editor_search_selection_anchor, Some(4));
                assert_eq!(app.settings_kb_editing, field == "keybinding");
                if field == "number" {
                    assert!(app.settings_value_editing);
                    assert_eq!(app.settings_value_buffer, "4");
                }

                // Returning focus to Settings restores its normal input route.
                app.terminal_panel_focused = false;
                assert!(app.settings_editor_has_focus());
                if field != "keybinding" {
                    assert!(app.focused_text_input_id().is_some());
                    handle_keyboard_event(
                        &mut app,
                        key_mod(KeyCode::Char('a'), KeyModifiers::CONTROL),
                    );
                    handle_keyboard_event(&mut app, key(KeyCode::Char('8')));
                    let value = if field == "number" {
                        &app.settings_value_buffer
                    } else {
                        &app.settings_editor_search
                    };
                    assert_eq!(value, "8");
                    assert_eq!(&*input.lock().unwrap(), b"7\x01");
                }
            }
        }
    }

    #[test]
    fn f11_exits_zen_mode_with_editor_or_terminal_focus() {
        for (terminal, customized) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut app = App::test_new();
            let mut tab = crate::app::Tab::new_file(crate::editor::Editor::new());
            if terminal {
                tab.kind = crate::app::TabKind::Terminal;
                tab.terminal_idx = Some(0);
            }
            app.tabs = vec![tab];
            app.active_tab = 0;
            app.active_pane = ActivePane::Editor;
            let shortcut = if customized {
                KeyCode::F(7)
            } else {
                KeyCode::F(11)
            };
            if customized {
                app.keybindings
                    .iter_mut()
                    .find(|binding| binding.id == "toggle_zen")
                    .unwrap()
                    .assign(KeyModifiers::NONE, shortcut, None);
            }
            app.execute_palette_command("toggle_zen");
            assert!(!handle_keyboard_event(&mut app, key(shortcut)));
            assert!(!app.zen_mode);
            assert!(app.show_tab_bar);
        }
    }

    #[test]
    fn ctrl_backtick_toggles_right_terminal_with_one_press() {
        let mut app = App::test_new();
        let shortcut = key_mod(KeyCode::Char('`'), KeyModifiers::CONTROL);

        assert!(!app.show_terminal_sidebar);
        assert!(!handle_keyboard_event(&mut app, shortcut));
        assert!(app.show_terminal_sidebar);
        assert!(app.docked_terminal_has_focus());

        assert!(!handle_keyboard_event(&mut app, shortcut));
        assert!(!app.show_terminal_sidebar);
    }

    #[test]
    fn reassigned_terminal_chord_works_with_terminal_focus_and_keeps_shell_keys() {
        let mut app = App::test_new();
        app.settings_persistence_enabled = false;
        let binding = app
            .keybindings
            .iter_mut()
            .find(|binding| binding.id == "toggle_terminal")
            .unwrap();
        binding.assign(
            KeyModifiers::CONTROL,
            KeyCode::F(6),
            Some((KeyModifiers::NONE, KeyCode::F(7))),
        );
        let mut pty = crate::terminal::TerminalEmulator::test_with_output(40, 20, "");
        let input = pty.test_capture_input();
        app.terminals[0].terminal_pty = Some(pty);
        app.terminals[0].dock = crate::app::TerminalDock::Right;
        app.show_terminal_sidebar = true;
        app.terminal_panel_focused = true;

        assert!(
            app.resolve_shortcut((KeyModifiers::CONTROL, KeyCode::Char('`')), None)
                .is_none()
        );
        assert!(
            app.resolve_shortcut((KeyModifiers::CONTROL, KeyCode::Char('k')), None)
                .is_none()
        );
        handle_keyboard_event(&mut app, key_mod(KeyCode::F(6), KeyModifiers::CONTROL));
        assert!(app.chord_pending);
        handle_keyboard_event(&mut app, key(KeyCode::F(7)));
        assert!(!app.show_terminal_sidebar);
        assert!(input.lock().unwrap().is_empty());
    }

    #[test]
    fn reopen_closed_shortcut_in_terminal_follows_its_live_context() {
        use crate::app::{Tab, TabKind, TerminalDock};

        for docked in [false, true] {
            for (fullscreen, when, should_reopen) in [
                (false, None, true),
                (true, None, false),
                (false, Some("editorTextFocus"), false),
                (true, Some("terminalFocus && terminalAltScreen"), true),
            ] {
                let mut app = App::test_new();
                let mut terminal = crate::terminal::TerminalEmulator::test_with_output(
                    40,
                    20,
                    if fullscreen { "\x1b[?1049h" } else { "" },
                );
                let input = terminal.test_capture_input();
                app.terminals[0].terminal_pty = Some(terminal);
                if docked {
                    app.terminals[0].dock = TerminalDock::Right;
                    app.show_terminal_sidebar = true;
                    app.terminal_panel_focused = true;
                } else {
                    let mut tab = Tab::new_file(crate::editor::Editor::new());
                    tab.kind = TabKind::Terminal;
                    tab.terminal_idx = Some(0);
                    app.tabs = vec![tab];
                }
                app.active_tab = 0;
                app.active_pane = ActivePane::Editor;
                assert_eq!(app.focused_terminal_is_fullscreen(), fullscreen);
                if let Some(when) = when {
                    App::apply_shortcut_overrides(
                        &mut app.keybindings,
                        &[crate::settings::KeybindingSetting {
                            command: Some("reopen_closed".into()),
                            when: Some(when.into()),
                            ..Default::default()
                        }],
                    );
                }

                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("closed.txt");
                std::fs::write(&path, "Reopened content").unwrap();
                app.closed_tab_paths.push_back((path.clone(), 0, 0));
                handle_keyboard_event(
                    &mut app,
                    key_mod(
                        KeyCode::Char('T'),
                        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                    ),
                );
                assert_eq!(
                    app.closed_tab_paths.is_empty(),
                    should_reopen,
                    "docked={docked} fullscreen={fullscreen} {when:?}"
                );
                assert_eq!(input.lock().unwrap().is_empty(), should_reopen);
                if should_reopen {
                    assert!(app.focused_terminal_index().is_none());
                    assert!(
                        app.tabs[app.active_tab]
                            .editor
                            .file_path
                            .as_ref()
                            .is_some_and(|file| file.ends_with("closed.txt"))
                    );
                }
            }
        }
    }

    #[test]
    fn terminal_focus_keeps_shell_editing_keys_available() {
        let mut app = App::test_new();
        let mut pty = crate::terminal::TerminalEmulator::test_with_output(40, 20, "");
        let input = pty.test_capture_input();
        app.terminals[0].terminal_pty = Some(pty);
        app.terminals[0].dock = crate::app::TerminalDock::Right;
        app.show_terminal_sidebar = true;
        app.terminal_panel_focused = true;
        for (code, modifiers, expected) in [
            ('f', KeyModifiers::ALT, b"\x1bf".as_slice()),
            ('r', KeyModifiers::CONTROL, b"\x12".as_slice()),
            ('c', KeyModifiers::CONTROL, b"\x03".as_slice()),
        ] {
            handle_keyboard_event(&mut app, key_mod(KeyCode::Char(code), modifiers));
            let bytes = std::mem::take(&mut *input.lock().unwrap());
            assert_eq!(bytes, expected);
        }
    }

    #[test]
    fn command_palette_over_terminal_owns_its_editing_shortcuts() {
        let mut app = App::test_new();
        app.active_pane = ActivePane::Editor;
        app.terminals[0].dock = crate::app::TerminalDock::Right;
        app.show_terminal_sidebar = true;
        app.terminal_panel_focused = true;
        app.open_palette();
        app.palette.query = "theme".into();
        app.palette.cursor = app.palette.query.len();

        handle_keyboard_event(&mut app, key_mod(KeyCode::Char('a'), KeyModifiers::CONTROL));

        assert_eq!(app.palette.selection_anchor, Some(0));
        assert!(app.docked_terminal_has_focus());
    }

    // ── Exit confirmation dialog ──────────────────────────────────────

    #[test]
    fn ctrl_q_always_opens_exit_confirmation() {
        for modified in [false, true] {
            let mut app = App::test_new();
            let mut editor = crate::editor::Editor::new();
            editor.modified = modified;
            app.tabs = vec![crate::app::Tab::new_file(editor)];
            app.active_tab = 0;
            app.active_pane = ActivePane::Editor;
            app.keybindings.clear();

            assert!(!handle_keyboard_event(
                &mut app,
                key_mod(KeyCode::Char('q'), KeyModifiers::CONTROL),
            ));
            assert!(app.exit_confirm_active);
            assert!(!app.exit_keep_unsaved_quit);
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.tabs[0].editor.modified, modified);

            assert!(!handle_keyboard_event(&mut app, key(KeyCode::Esc)));
            assert!(!app.exit_confirm_active);
        }
    }

    #[test]
    fn exit_confirm_y_returns_true() {
        let mut app = App::test_new();
        app.exit_confirm_active = true;
        assert!(handle_keyboard_event(&mut app, key(KeyCode::Char('y'))));
    }

    #[test]
    fn exit_confirm_d_discards_and_exits() {
        let mut app = App::test_new();
        app.exit_confirm_active = true;
        assert!(handle_keyboard_event(&mut app, key(KeyCode::Char('d'))));
        assert!(
            app.exit_discard_quit,
            "discard must also suppress unsaved session recovery"
        );
    }

    #[test]
    fn exit_confirm_n_cancels() {
        let mut app = App::test_new();
        app.exit_confirm_active = true;
        let exited = handle_keyboard_event(&mut app, key(KeyCode::Char('n')));
        assert!(!exited);
        assert!(!app.exit_confirm_active);
    }

    #[test]
    fn exit_confirm_esc_cancels() {
        let mut app = App::test_new();
        app.exit_confirm_active = true;
        let exited = handle_keyboard_event(&mut app, key(KeyCode::Esc));
        assert!(!exited);
        assert!(!app.exit_confirm_active);
    }

    #[test]
    fn exit_confirm_k_keeps_unsaved() {
        let mut app = App::test_new();
        app.exit_confirm_active = true;
        let exited = handle_keyboard_event(&mut app, key(KeyCode::Char('k')));
        assert!(!exited);
        assert!(!app.exit_confirm_active);
        assert!(app.exit_keep_unsaved_quit);
    }

    #[test]
    fn exit_confirm_unknown_key_stays_active() {
        let mut app = App::test_new();
        app.exit_confirm_active = true;
        let exited = handle_keyboard_event(&mut app, key(KeyCode::Char('z')));
        assert!(!exited);
        assert!(app.exit_confirm_active);
    }

    #[test]
    fn ctrl_a_is_owned_by_focused_search_field_before_editor_keybindings() {
        let mut app = App::test_new();
        app.search_active = true;
        app.focus_text_input(TextInputId::SearchFind);
        app.search_query = "needle".into();
        app.search_cursor = app.search_query.len();
        app.search_selection_anchor = None;

        handle_keyboard_event(&mut app, key_mod(KeyCode::Char('a'), KeyModifiers::CONTROL));

        assert_eq!(app.search_cursor, app.search_query.len());
        assert_eq!(app.search_selection_anchor, Some(0));
    }

    #[test]
    fn ctrl_a_is_owned_by_settings_search_field_before_editor_keybindings() {
        let mut app = App::test_new();
        app.open_settings_tab();
        app.settings_focus_categories = false;
        app.active_pane = ActivePane::Editor;
        app.settings_editor_search = "font size".into();
        app.settings_editor_search_cursor = app.settings_editor_search.len();
        app.settings_editor_search_selection_anchor = None;

        handle_keyboard_event(&mut app, key_mod(KeyCode::Char('a'), KeyModifiers::CONTROL));

        assert_eq!(
            app.settings_editor_search_cursor,
            app.settings_editor_search.len()
        );
        assert_eq!(app.settings_editor_search_selection_anchor, Some(0));
    }

    #[test]
    fn numeric_settings_input_precedes_custom_digit_keybindings() {
        let mut app = App::test_new();
        app.open_settings_tab();
        let binding = app
            .keybindings
            .iter_mut()
            .find(|binding| binding.id == "toggle_explorer")
            .expect("toggle explorer keybinding");
        binding.modifiers = KeyModifiers::empty();
        binding.code = KeyCode::Char('7');
        let explorer_was_visible = app.show_explorer;
        app.begin_numeric_setting_edit("tab_size", "4");

        handle_keyboard_event(&mut app, key(KeyCode::Char('7')));

        assert_eq!(app.settings_value_buffer, "7");
        assert_eq!(app.show_explorer, explorer_was_visible);
    }

    #[test]
    fn ctrl_x_does_not_fall_through_to_editor_when_search_field_is_focused() {
        let mut app = App::test_new();
        let mut editor = crate::editor::Editor::test_with_text("editor text");
        editor.cursor_line = 0;
        editor.cursor_col = 6;
        editor.selection_anchor = Some((0, 0));
        app.tabs.push(crate::app::Tab::new_file(editor));
        app.active_tab = 0;
        app.search_active = true;
        app.search_input_focused = true;
        app.search_query = "needle".into();
        app.search_cursor = app.search_query.len();
        app.search_selection_anchor = None;

        handle_keyboard_event(&mut app, key_mod(KeyCode::Char('x'), KeyModifiers::CONTROL));

        assert_eq!(
            app.editor().map(|editor| editor.rope.to_string()),
            Some("editor text".to_string())
        );
        assert_eq!(app.search_query, "needle");
    }

    #[test]
    fn altgr_characters_are_owned_by_the_focused_search_field() {
        let mut app = App::test_new();
        app.active_pane = ActivePane::Editor;
        app.tabs.push(crate::app::Tab::new_file(
            crate::editor::Editor::test_with_text("editor"),
        ));
        app.active_tab = 0;
        app.search_active = true;
        app.search_input_focused = true;

        for character in ['\\', '}'] {
            handle_keyboard_event(
                &mut app,
                key_mod(
                    KeyCode::Char(character),
                    KeyModifiers::CONTROL | KeyModifiers::ALT,
                ),
            );
        }

        assert_eq!(app.search_query, "\\}");
        assert_eq!(app.editor().expect("editor").rope.to_string(), "editor");
    }

    #[test]
    fn visible_unfocused_search_does_not_capture_editor_typing() {
        let mut app = App::test_new();
        app.active_pane = ActivePane::Editor;
        app.tabs.push(crate::app::Tab::new_file(
            crate::editor::Editor::test_with_text("editor"),
        ));
        app.active_tab = 0;
        app.search_active = true;
        app.search_input_focused = false;
        app.search_query = "needle".into();

        handle_keyboard_event(&mut app, key(KeyCode::Char('x')));
        handle_keyboard_event(
            &mut app,
            key_mod(
                KeyCode::Char('\\'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );

        assert_eq!(app.search_query, "needle");
        assert_eq!(app.editor().expect("editor").rope.to_string(), "x\\editor");
    }

    // ── Menu bar ──────────────────────────────────────────────────────

    #[test]
    fn menu_esc_closes() {
        let mut app = App::test_new();
        app.menu_active = true;
        app.menu_open = true;
        handle_keyboard_event(&mut app, key(KeyCode::Esc));
        assert!(!app.menu_active);
        assert!(!app.menu_open);
    }

    #[test]
    fn menu_left_right_cycles_selection() {
        let mut app = App::test_new();
        app.menu_active = true;
        app.menu_open = true;
        app.menu_selected = 0;
        app.menu_item_selected = 2;

        handle_keyboard_event(&mut app, key(KeyCode::Right));
        assert_eq!(app.menu_selected, 1);
        assert_eq!(app.menu_item_selected, 0);

        // Wrap around with Left from 0 -> last
        app.menu_selected = 0;
        handle_keyboard_event(&mut app, key(KeyCode::Left));
        let count = App::menu_labels().len();
        assert_eq!(app.menu_selected, count - 1);
    }

    #[test]
    fn menu_down_opens_closed_menu() {
        let mut app = App::test_new();
        app.menu_active = true;
        app.menu_open = false;
        handle_keyboard_event(&mut app, key(KeyCode::Down));
        assert!(app.menu_open);
        assert_eq!(app.menu_item_selected, 0);
    }

    // ── Change directory dialog ───────────────────────────────────────

    #[test]
    fn change_dir_esc_closes() {
        let mut app = App::test_new();
        app.change_dir_active = true;
        let exited = handle_keyboard_event(&mut app, key(KeyCode::Esc));
        assert!(!exited);
        assert!(!app.change_dir_active);
    }

    // ── Tab context menu ──────────────────────────────────────────────

    #[test]
    fn tab_context_esc_closes() {
        let mut app = App::test_new();
        app.tab_context_active = true;
        handle_keyboard_event(&mut app, key(KeyCode::Esc));
        assert!(!app.tab_context_active);
    }

    #[test]
    fn tab_context_up_down_navigates() {
        let mut app = App::test_new();
        app.tab_context_active = true;
        app.tab_context_selected = 0;

        handle_keyboard_event(&mut app, key(KeyCode::Down));
        assert!(app.tab_context_selected >= 1);

        let saved = app.tab_context_selected;
        handle_keyboard_event(&mut app, key(KeyCode::Up));
        assert!(app.tab_context_selected < saved);
    }

    // ── Shortcuts reference ───────────────────────────────────────────

    #[test]
    fn shortcuts_esc_dismisses() {
        let mut app = App::test_new();
        app.shortcuts_active = true;
        app.active_pane = ActivePane::Editor;
        let exited = handle_keyboard_event(&mut app, key(KeyCode::Esc));
        assert!(!exited);
        assert!(!app.shortcuts_active);
    }

    // ── Ctrl+F activates search ───────────────────────────────────────

    #[test]
    fn ctrl_f_activates_search() {
        let mut app = App::test_new();
        app.tabs
            .push(crate::app::Tab::new_file(crate::editor::Editor::new()));
        app.active_pane = ActivePane::Editor;
        app.search_active = false;
        let exited =
            handle_keyboard_event(&mut app, key_mod(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert!(!exited);
        assert!(app.search_active);
        assert!(app.search_input_focused);
        assert!(!app.replace_mode);
    }

    // ── Ctrl+H activates search & replace ─────────────────────────────

    #[test]
    fn ctrl_h_activates_replace() {
        let mut app = App::test_new();
        app.tabs
            .push(crate::app::Tab::new_file(crate::editor::Editor::new()));
        app.active_pane = ActivePane::Editor;
        app.search_active = false;
        let exited =
            handle_keyboard_event(&mut app, key_mod(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert!(!exited);
        assert!(app.search_active);
        assert!(app.search_input_focused);
        assert!(app.replace_mode);
    }

    // ── Ctrl+P activates quick open ───────────────────────────────────

    #[test]
    fn ctrl_p_activates_quick_open() {
        let mut app = App::test_new();
        app.active_pane = ActivePane::Editor;
        app.quick_open_active = false;
        let exited =
            handle_keyboard_event(&mut app, key_mod(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(!exited);
        assert!(app.quick_open_active);
    }
}
