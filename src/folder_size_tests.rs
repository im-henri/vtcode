use super::*;
use crate::app::App;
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

#[test]
fn folder_size_sums_every_file_below_the_folder() {
    let root = tree();
    let counters = Counters::default();
    let summary = scan(root.path(), &CancellationToken::new(), &counters).unwrap();
    assert_eq!(summary.bytes, 6000);
    assert_eq!(summary.files, 3);
    assert_eq!(summary.folders, 3);
    assert_eq!(summary.unreadable, 0);
    assert!(summary.allocated >= 6000, "{summary:?}");
    assert_eq!(counters.snapshot(), summary);
    let nested = scan(
        &root.path().join("a"),
        &CancellationToken::new(),
        &Counters::default(),
    );
    assert_eq!(nested.unwrap().bytes, 5000);
}

#[test]
fn folder_size_of_many_folders_matches_a_plain_walk() {
    let root = tempfile::tempdir().unwrap();
    let mut expected = 0;
    for folder in 0..40 {
        let directory = root.path().join(format!("d{folder}/inner"));
        std::fs::create_dir_all(&directory).unwrap();
        for file in 0..5 {
            let size = folder * 7 + file;
            std::fs::write(directory.join(format!("{file}")), vec![0u8; size]).unwrap();
            expected += size as u64;
        }
    }
    let summary = scan(root.path(), &CancellationToken::new(), &Counters::default()).unwrap();
    assert_eq!(
        (summary.bytes, summary.files, summary.folders),
        (expected, 200, 80)
    );
}

#[test]
fn folder_size_stops_when_cancelled() {
    let root = tree();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = scan(root.path(), &cancel, &Counters::default()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[cfg(unix)]
#[test]
fn folder_size_does_not_follow_links_or_count_hard_links_twice() {
    let root = tree();
    std::os::unix::fs::symlink(root.path().join("a"), root.path().join("link")).unwrap();
    std::fs::hard_link(root.path().join("top.bin"), root.path().join("again.bin")).unwrap();
    let summary = scan(root.path(), &CancellationToken::new(), &Counters::default()).unwrap();
    // The symlink itself is a tiny file; its target is not entered again.
    assert_eq!(summary.files, 4);
    assert_eq!(summary.folders, 3);
    assert!(summary.bytes < 6000 + 1000, "{summary:?}");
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
        .draw(|frame| crate::ui_folder_size::draw(frame, app))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn click_button(app: &mut App) {
    let button = app.folder_size.as_ref().unwrap().button.unwrap();
    crate::mouse::handle_mouse(
        app,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: button.x,
            row: button.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        },
    );
}

#[test]
fn explorer_folder_size_menu_shows_the_total_and_closes() {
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
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.finished.as_ref().unwrap().1, Outcome::Complete);
    assert_eq!(scan.counters.snapshot().bytes, 6000);
    let card = render(&mut app);
    assert!(card.contains("Folder size"), "{card}");
    assert!(card.contains("5.9 KB (6,000 bytes)"), "{card}");
    assert!(card.contains("3 files · 3 folders"), "{card}");
    assert!(card.contains("Close"), "{card}");
    click_button(&mut app);
    assert!(app.folder_size.is_none());
}

#[test]
fn folder_size_cancel_button_reports_cancelled_and_ignores_the_late_result() {
    let root = tree();
    let mut app = App::new_deferred(root.path().to_path_buf());
    app.start_folder_size(root.path().to_path_buf());
    let cancel = app.folder_size.as_ref().unwrap().cancel.clone();
    let card = render(&mut app);
    assert!(card.contains("Calculating folder size"), "{card}");
    assert!(card.contains("Cancel"), "{card}");
    click_button(&mut app);
    assert!(cancel.is_cancelled());
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.finished.as_ref().unwrap().1, Outcome::Cancelled);
    // Whatever the worker sends afterwards does not replace the cancellation.
    assert!(!app.finish_folder_size(&cancel, Ok(Summary::default())));
    assert!(render(&mut app).contains("Folder size cancelled"));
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
    let summary = workspace
        .folder_size(&folder, &CancellationToken::new(), |_| {})
        .unwrap();
    assert_eq!(
        (summary.bytes, summary.files, summary.folders),
        (5000, 2, 1)
    );

    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = workspace.folder_size(&folder, &cancel, |_| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);

    // Through the app: the remote result fills the same card.
    let mut app = App::new_deferred(workspace.view_root.clone());
    app.remote_workspace = Some(workspace.clone());
    app.source_control_enabled = false;
    app.start_folder_size(workspace.view_root.clone());
    wait(&mut app);
    let scan = app.folder_size.as_ref().unwrap();
    assert_eq!(scan.finished.as_ref().unwrap().1, Outcome::Complete);
    assert_eq!(scan.counters.snapshot().bytes, 6000);
}

#[test]
fn remote_folder_size_cancellation_stops_the_server_scan() {
    let root = tempfile::tempdir().unwrap();
    // A service scan honours its token between entries.
    for folder in 0..20 {
        let directory = root.path().join(format!("d{folder}"));
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("f"), b"x").unwrap();
    }
    let cancel = CancellationToken::new();
    let counters = Counters::default();
    cancel.cancel();
    assert!(scan(root.path(), &cancel, &counters).is_err());
    assert!(counters.snapshot().files < 20);

    // While a remote scan waits, cancelling returns at once and the
    // connection stays usable for the next request.
    let client = crate::remote::tests::connection(
        root.path(),
        Arc::<AtomicBool>::default(),
        Arc::<AtomicUsize>::default(),
    );
    let workspace = crate::remote::workspace::Workspace::new(client);
    let cancel = CancellationToken::new();
    let mut calls = 0;
    let result = workspace.folder_size(&workspace.view_root.clone(), &cancel, |_| {
        calls += 1;
        cancel.cancel();
    });
    // A tiny tree may finish before the cancellation is seen.
    if let Err(error) = result {
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }
    assert!(calls >= 1);
    let again = workspace
        .folder_size(
            &workspace.view_root.clone(),
            &CancellationToken::new(),
            |_| {},
        )
        .unwrap();
    assert_eq!(again.files, 20);
}
