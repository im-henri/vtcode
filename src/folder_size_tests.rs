use super::*;
use crate::app::{App, TabKind};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::sync::{Arc, atomic::AtomicBool, atomic::AtomicUsize};

/// 3 files of 1000, 2000 and 3000 bytes in 2 nested folders, plus an empty one.
fn tree() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("a/b")).unwrap();
    std::fs::create_dir(root.path().join("empty")).unwrap();
    std::fs::write(root.path().join("top.bin"), vec![1u8; 1000]).unwrap();
    std::fs::write(root.path().join("a/mid.bin"), vec![2u8; 2000]).unwrap();
    std::fs::write(root.path().join("a/b/deep.bin"), vec![3u8; 3000]).unwrap();
    root
}

fn entry<'a>(report: &'a Report, name: &str) -> &'a Entry {
    report
        .entries
        .iter()
        .find(|entry| entry.kind == EntryKind::Folder && entry.name == name)
        .unwrap_or_else(|| panic!("no row {name} in {report:?}"))
}

#[test]
fn folder_size_sums_every_file_below_the_folder() {
    let root = tree();
    let progress = Progress::default();
    let report = scan(root.path(), &CancellationToken::new(), &progress).unwrap();
    let total = report.total;
    assert_eq!(total.bytes, 6000);
    assert_eq!(total.files, 3);
    assert_eq!(total.folders, 3);
    assert_eq!(total.unreadable, 0);
    assert!(total.allocated >= 6000, "{total:?}");
    assert_eq!(progress.total(), total);
    let nested = scan(
        &root.path().join("a"),
        &CancellationToken::new(),
        &Progress::default(),
    );
    assert_eq!(nested.unwrap().total.bytes, 5000);
}

#[test]
fn folder_size_breaks_the_total_down_by_direct_subfolder() {
    let root = tree();
    let report = scan(root.path(), &CancellationToken::new(), &Progress::default()).unwrap();
    // Largest first: a (5000, with its nested b), the loose file, then empty.
    let kinds: Vec<_> = report
        .entries
        .iter()
        .map(|entry| (entry.kind, entry.name.as_str(), entry.summary.bytes))
        .collect();
    assert_eq!(
        kinds,
        [
            (EntryKind::Folder, "a", 5000),
            (EntryKind::Files, "", 1000),
            (EntryKind::Folder, "empty", 0),
        ]
    );
    let a = entry(&report, "a").summary;
    assert_eq!((a.files, a.folders), (2, 1));
    let sum: u64 = report.entries.iter().map(|entry| entry.summary.bytes).sum();
    assert_eq!(sum, report.total.bytes);
}

#[test]
fn folder_size_folds_rows_beyond_the_limit_into_one() {
    let root = tempfile::tempdir().unwrap();
    let mut expected = 0;
    for folder in 0..REPORT_ROWS + 40 {
        let directory = root.path().join(format!("d{folder}/inner"));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("f"), vec![0u8; folder]).unwrap();
        expected += folder as u64;
    }
    let report = scan(root.path(), &CancellationToken::new(), &Progress::default()).unwrap();
    assert_eq!(
        (report.total.bytes, report.total.files, report.total.folders),
        (
            expected,
            REPORT_ROWS as u64 + 40,
            2 * (REPORT_ROWS as u64 + 40)
        )
    );
    assert_eq!(report.entries.len(), REPORT_ROWS);
    let last = report.entries.last().unwrap();
    assert_eq!(last.kind, EntryKind::Others);
    assert_eq!(last.name, "41");
    let sum: u64 = report.entries.iter().map(|entry| entry.summary.bytes).sum();
    assert_eq!(sum, expected);
    assert_eq!(report.entries[0].name, format!("d{}", REPORT_ROWS + 39));
}

#[test]
fn folder_size_stops_when_cancelled() {
    let root = tree();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = scan(root.path(), &cancel, &Progress::default()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[cfg(unix)]
#[test]
fn folder_size_does_not_follow_links_or_count_hard_links_twice() {
    let root = tree();
    std::os::unix::fs::symlink(root.path().join("a"), root.path().join("link")).unwrap();
    std::fs::hard_link(root.path().join("top.bin"), root.path().join("again.bin")).unwrap();
    let report = scan(root.path(), &CancellationToken::new(), &Progress::default()).unwrap();
    // The symlink itself is a tiny file; its target is not entered again.
    assert_eq!(report.total.files, 4);
    assert_eq!(report.total.folders, 3);
    assert!(report.total.bytes < 6000 + 1000, "{report:?}");
}

#[test]
fn folder_size_counts_formatting() {
    assert_eq!(group(0), "0");
    assert_eq!(group(1234567), "1,234,567");
    assert_eq!(format_total(512), "512 B");
    assert_eq!(format_total(2048), "2.0 KB (2,048 bytes)");
    let summary = Summary {
        files: 1,
        folders: 1001,
        ..Summary::default()
    };
    assert_eq!(describe_counts(&summary), "1 file · 1,001 folders");
}

fn wait(app: &mut App) {
    app.wait_for_background(std::time::Duration::from_secs(10), |app| {
        app.folder_size
            .as_ref()
            .is_none_or(|scan| scan.finished.is_some())
    });
}

fn render(app: &mut App) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui_folder_size::draw_tab(frame, app, frame.area()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

fn click(app: &mut App, hit: Hit) {
    let rect = app
        .folder_size
        .as_ref()
        .unwrap()
        .hits
        .iter()
        .find(|(_, candidate)| *candidate == hit)
        .unwrap_or_else(|| panic!("{hit:?} is not drawn"))
        .0;
    // Only the tab is drawn here, so go to its handler directly.
    crate::ui_folder_size::tab_mouse(
        app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        },
    );
}

fn press(app: &mut App, code: KeyCode) {
    crate::input_keyboard::handle_keyboard_event(app, KeyEvent::new(code, KeyModifiers::NONE));
}

fn row_index(app: &App, name: &str) -> usize {
    app.folder_size_rows()
        .iter()
        .position(|row| matches!(row, Row::Entry(entry) if entry.name == name))
        .unwrap()
}

#[test]
fn explorer_folder_size_opens_a_tab_with_the_breakdown() {
    let root = tree();
    let mut app = App::new_deferred(root.path().to_path_buf());
    app.source_control_enabled = false;
    app.explorer = crate::explorer::FileExplorer::new(root.path().to_path_buf());
    app.explorer_context_target = Some(root.path().join("a"));
    assert!(
        app.explorer_context_menu_items()
            .contains(&"Calculate Folder Size")
    );
    app.explorer_context_target = Some(root.path().join("top.bin"));
    assert!(
        !app.explorer_context_menu_items()
            .contains(&"Calculate Folder Size")
    );
    app.explorer_context_target = Some(root.path().to_path_buf());
    let items = app.explorer_context_menu_items();
    let index = items
        .iter()
        .position(|item| *item == "Calculate Folder Size")
        .expect("the workspace root has the item");
    app.explorer_context_active = true;
    app.execute_explorer_context(index);
    assert!(app.folder_size_tab_active());
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.finished.as_ref().unwrap().1, Outcome::Complete);
    assert_eq!(scan.progress.total().bytes, 6000);
    let tab = render(&mut app);
    assert!(tab.contains("Folder size"), "{tab}");
    assert!(tab.contains("5.9 KB (6,000 bytes)"), "{tab}");
    assert!(tab.contains("3 files · 3 folders"), "{tab}");
    assert!(tab.contains("▸ a"), "{tab}");
    assert!(tab.contains("83.3%"), "{tab}");
    assert!(tab.contains("(files in this folder)"), "{tab}");
    assert!(tab.contains("16.7%"), "{tab}");
    assert!(!tab.contains("↑ .."), "no way above the workspace: {tab}");
    assert!(app.folder_size_parent().is_none());
    let name = root.path().file_name().unwrap().to_string_lossy();
    assert_eq!(app.folder_size_title(), format!("Size: {name}"));

    // Enter on a folder scans into it; Backspace goes back up.
    let a = row_index(&app, "a");
    app.folder_size.as_mut().unwrap().selected = a;
    app.active_pane = crate::app::ActivePane::Editor;
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.target, root.path().join("a"));
    assert_eq!(scan.progress.total().bytes, 5000);
    assert!(app.folder_size_tab_active(), "the same tab shows it");
    assert!(render(&mut app).contains("↑ .."));
    press(&mut app, KeyCode::Backspace);
    wait(&mut app);
    assert_eq!(
        app.folder_size.as_ref().unwrap().target,
        root.path().to_path_buf()
    );
    // At the workspace root, Backspace stays put.
    let started = app.folder_size.as_ref().unwrap().started;
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.folder_size.as_ref().unwrap().started, started);
    assert_eq!(app.folder_size.as_ref().unwrap().target, root.path());

    // A double click on a row opens it too; one click only selects.
    render(&mut app);
    let a = row_index(&app, "a");
    click(&mut app, Hit::Row(a));
    assert_eq!(app.folder_size.as_ref().unwrap().selected, a);
    assert_eq!(app.folder_size.as_ref().unwrap().target, root.path());
    click(&mut app, Hit::Row(a));
    wait(&mut app);
    assert_eq!(
        app.folder_size.as_ref().unwrap().target,
        root.path().join("a")
    );

    // Closing the tab drops the scan.
    app.close_tabs_of_kind(TabKind::FolderSize);
    assert!(app.folder_size.is_none());
}

#[test]
fn folder_size_rows_put_the_numbers_beside_the_name() {
    let root = tree();
    let mut app = App::new_deferred(root.path().to_path_buf());
    app.start_folder_size(root.path().to_path_buf());
    wait(&mut app);
    let tab = render(&mut app);
    let line = tab
        .lines()
        .find(|line| line.contains("▸ a"))
        .unwrap_or_else(|| panic!("{tab}"));
    // Size, share and files come first; the name follows them closely
    // instead of being pushed to the far side of a wide tab.
    let name = line.find("▸ a").unwrap();
    assert!(line[..name].contains("4.9 KB"), "{line}");
    assert!(line[..name].contains("83.3%"), "{line}");
    assert!(line[..name].chars().count() < 60, "{line}");
    let title = tab.lines().next().unwrap();
    let rescan = title.find("Rescan").unwrap();
    assert!(
        title[..rescan].trim_end().chars().count() + 4 >= title[..rescan].chars().count(),
        "the button follows the title: {title}"
    );
    assert!(tab.contains("right-click for more"), "{tab}");
}

#[test]
fn folder_size_row_menu_reveals_and_deletes_a_subfolder() {
    let root = tree();
    let mut app = App::new_deferred(root.path().to_path_buf());
    app.source_control_enabled = false;
    app.explorer = crate::explorer::FileExplorer::new(root.path().to_path_buf());
    app.start_folder_size(root.path().to_path_buf());
    wait(&mut app);

    // A right click on a row through the whole workbench opens its menu.
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let a = row_index(&app, "a");
    let rect = app
        .folder_size
        .as_ref()
        .unwrap()
        .hits
        .iter()
        .find(|(_, hit)| *hit == Hit::Row(a))
        .unwrap()
        .0;
    crate::mouse::handle_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: rect.x + 2,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(app.context_menu_active);
    let labels: Vec<_> = app
        .context_menu_items
        .iter()
        .map(|item| item.label.as_str())
        .collect();
    assert_eq!(
        labels,
        [
            "Open",
            "Reveal in Explorer",
            "Reveal in File Explorer",
            "Open in Terminal",
            "Copy Path",
            "Delete…"
        ]
    );
    assert_eq!(app.folder_size.as_ref().unwrap().selected, a);

    // The loose files row has no Open or Delete.
    let files = app
        .folder_size_rows()
        .iter()
        .position(|row| matches!(row, Row::Entry(entry) if entry.kind == EntryKind::Files))
        .unwrap();
    app.open_folder_size_context_menu(files, 0, 0);
    assert!(
        app.context_menu_items
            .iter()
            .all(|item| !matches!(item.label.as_str(), "Open" | "Delete…"))
    );

    // Delete asks first, then removes the row without rescanning.
    app.open_folder_size_context_menu(a, 0, 0);
    app.context_menu_active = false;
    app.execute_palette_command("folder_size_delete");
    assert!(app.confirm_delete_active);
    assert_eq!(app.confirm_delete_targets, [root.path().join("a")]);
    assert!(root.path().join("a").exists(), "nothing before confirming");
    let started = app.folder_size.as_ref().unwrap().started;
    app.execute_confirm_delete(true);
    app.wait_for_background(std::time::Duration::from_secs(10), |app| {
        !app.bg_filesystem_action_running
    });
    assert!(!root.path().join("a").exists());
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.started, started, "no rescan for a direct subfolder");
    let report = scan.progress.report();
    assert_eq!(report.total.bytes, 1000);
    assert_eq!(report.total.files, 1);
    assert_eq!(report.total.folders, 1);
    assert!(
        report
            .entries
            .iter()
            .all(|entry| entry.name != "a" || entry.kind != EntryKind::Folder)
    );

    // The Delete key asks about the selected subfolder.
    let empty = row_index(&app, "empty");
    app.folder_size.as_mut().unwrap().selected = empty;
    app.active_pane = crate::app::ActivePane::Editor;
    press(&mut app, KeyCode::Delete);
    assert!(app.confirm_delete_active);
    assert_eq!(app.confirm_delete_targets, [root.path().join("empty")]);
    app.execute_confirm_delete(false);
    assert!(root.path().join("empty").exists());
}

#[test]
fn deleting_inside_a_subfolder_rescans_and_deleting_the_folder_closes_the_tab() {
    let root = tree();
    let mut app = App::new_deferred(root.path().to_path_buf());
    app.start_folder_size(root.path().to_path_buf());
    wait(&mut app);
    std::fs::remove_dir_all(root.path().join("a/b")).unwrap();
    let started = app.folder_size.as_ref().unwrap().started;
    app.folder_size_after_delete(&[root.path().join("a/b")], false);
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_ne!(scan.started, started);
    assert_eq!(scan.progress.total().bytes, 3000);
    app.folder_size_after_delete(&[root.path().to_path_buf()], false);
    assert!(app.folder_size.is_none());
    assert!(!app.folder_size_tab_active());
}

#[test]
fn folder_size_cancel_reports_cancelled_and_ignores_the_late_result() {
    let root = tree();
    let mut app = App::new_deferred(root.path().to_path_buf());
    app.start_folder_size(root.path().to_path_buf());
    let cancel = app.folder_size.as_ref().unwrap().cancel.clone();
    let tab = render(&mut app);
    assert!(tab.contains("Calculating"), "{tab}");
    assert!(tab.contains("Cancel"), "{tab}");
    click(&mut app, Hit::Cancel);
    assert!(cancel.is_cancelled());
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.finished.as_ref().unwrap().1, Outcome::Cancelled);
    // Whatever the worker sends afterwards does not replace the cancellation.
    assert!(!app.finish_folder_size(&cancel, Ok(Report::default())));
    let tab = render(&mut app);
    assert!(tab.contains("Cancelled"), "{tab}");
    assert!(tab.contains("incomplete"), "{tab}");
    assert!(!tab.contains(" Cancel "), "{tab}");
    // Rescan starts over.
    click(&mut app, Hit::Rescan);
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.finished.as_ref().unwrap().1, Outcome::Complete);
    assert_eq!(scan.progress.total().bytes, 6000);
}

#[test]
fn remote_folder_size_runs_on_the_server_and_cancels() {
    let root = tree();
    let client = crate::remote::tests::connection(
        root.path(),
        Arc::<AtomicBool>::default(),
        Arc::<AtomicUsize>::default(),
    );
    let workspace = crate::remote::workspace::Workspace::new(client);
    let folder = workspace.view_key(&crate::remote::RemotePath::new(b"a".to_vec()).unwrap());
    let report = workspace
        .folder_size(&folder, &CancellationToken::new(), |_| {})
        .unwrap();
    assert_eq!(
        (report.total.bytes, report.total.files, report.total.folders),
        (5000, 2, 1)
    );
    assert_eq!(entry(&report, "b").summary.bytes, 3000);

    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = workspace.folder_size(&folder, &cancel, |_| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);

    // Through the app: the remote result fills the same tab, and its rows
    // open remote subfolders. The workspace root has no parent row.
    let mut app = App::new_deferred(workspace.view_root.clone());
    app.remote_workspace = Some(workspace.clone());
    app.source_control_enabled = false;
    app.start_folder_size(workspace.view_root.clone());
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.finished.as_ref().unwrap().1, Outcome::Complete);
    assert_eq!(scan.progress.total().bytes, 6000);
    assert!(app.folder_size_parent().is_none());
    let a = row_index(&app, "a");
    app.open_folder_size_row(a);
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.progress.total().bytes, 5000);
    assert_eq!(app.folder_size_parent(), Some(workspace.view_root.clone()));
    let tab = render(&mut app);
    assert!(tab.contains("▸ b"), "{tab}");
}

#[test]
fn remote_folder_size_cancel_leaves_the_connection_usable() {
    let root = tempfile::tempdir().unwrap();
    for folder in 0..20 {
        let directory = root.path().join(format!("d{folder}"));
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("f"), b"x").unwrap();
    }
    let client = crate::remote::tests::connection(
        root.path(),
        Arc::<AtomicBool>::default(),
        Arc::<AtomicUsize>::default(),
    );
    let workspace = crate::remote::workspace::Workspace::new(client);
    let cancel = CancellationToken::new();
    let stopper = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1));
            cancel.cancel();
        })
    };
    // A tiny tree may finish before the cancellation is seen.
    if let Err(error) = workspace.folder_size(&workspace.view_root.clone(), &cancel, |_| {}) {
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }
    stopper.join().unwrap();
    let again = workspace
        .folder_size(
            &workspace.view_root.clone(),
            &CancellationToken::new(),
            |_| {},
        )
        .unwrap();
    assert_eq!(again.total.files, 20);
    assert_eq!(again.entries.len(), 20);
}
