use std::time::{Duration, Instant};

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect};

use super::{App, TabBarHits, dock_next_wait, draw_tab_bar_for_group};
use crate::settings::DockTabAlignment::{Center, Left};
use crate::{app::Tab, editor::Editor};

const FILES: [&str; 7] = [
    "authentication_provider.rs",
    "build_configuration.toml",
    "client_entry_point.rs",
    "database_connection.rs",
    "error_reporter.rs",
    "filesystem_helpers.rs",
    "graphics_constants.rs",
];

fn app_with_tabs(width: u16) -> App {
    let mut app = App::test_new();
    app.tabs = FILES
        .iter()
        .map(|name| {
            let mut editor = Editor::new();
            editor.file_path = Some(app.explorer.root.join(name));
            Tab::new_file(editor)
        })
        .collect();
    app.tab_bar_area = Some(Rect::new(3, 1, width, 1));
    app
}

fn paint(app: &App, group: usize, area: Rect, now: Instant) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(area.right() + 1, 16)).unwrap();
    terminal
        .draw(|frame| draw_tab_bar_for_group(frame, app, area, group, now))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn paint_with_breadcrumb(app: &mut App, area: Rect, now: Instant) -> Buffer {
    let breadcrumb = Rect::new(area.x, area.bottom(), area.width, 1);
    let mut terminal = Terminal::new(TestBackend::new(area.right() + 1, 16)).unwrap();
    terminal
        .draw(|frame| {
            draw_tab_bar_for_group(frame, app, area, 0, now);
            super::draw_breadcrumb(frame, app, breadcrumb);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn text_at(buffer: &Buffer, area: Rect) -> String {
    (area.x..area.right())
        .map(|x| buffer[(x, area.y)].symbol())
        .collect()
}

fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
    crate::mouse::handle_mouse(
        app,
        MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        },
    );
}

fn assert_centered(app: &App, area: Rect, hits: &TabBarHits) {
    let prefix = crate::ui_desks::controls(app, area, app.active_group).width;
    let left = area.x + prefix + hits.left.width;
    let right = hits.new_tab.x - hits.right.width;
    let start = hits.tabs.first().unwrap().1.x;
    let mut next = start;
    for &(_, rect, _) in &hits.tabs {
        assert_eq!(rect.x, next, "gap or overlap before {rect:?}");
        next = rect.right();
    }
    assert!(start >= left && next <= right);
    if hits.left.is_empty() && hits.right.is_empty() {
        assert!(
            (start - left).abs_diff(right - next) <= 1,
            "unbalanced tab margins"
        );
    } else {
        assert_eq!((start, next), (left, right));
    }
}

#[test]
fn dock_tabs_center_at_a_capped_width_and_scroll_only_on_overflow() {
    let mut app = app_with_tabs(50);
    let extra_tabs = app.tabs.split_off(3);
    let short = "main.rs";
    let long = "authentication_provider_configuration_for_local_testing.rs";
    app.tabs[0].editor.file_path = Some(app.explorer.root.join(short));
    app.tabs[1].editor.file_path = Some(app.explorer.root.join(long));
    let narrow = app.tab_bar_area.unwrap();
    let wide = Rect {
        width: 140,
        ..narrow
    };
    let now = Instant::now();
    app.set_dock_style_tabs(true);

    let frame = paint(&app, 0, wide, now);
    let hits = TabBarHits::new(&app, wide);
    assert_centered(&app, wide, &hits);
    assert!(hits.left.is_empty() && hits.right.is_empty());
    let short_rect = hits.tabs[0].1;
    let long_rect = hits.tabs[1].1;
    assert!(short_rect.x > wide.x + crate::ui_desks::controls(&app, wide, 0).width);
    assert_eq!(
        usize::from(short_rect.width),
        super::tab_label_width(&app, &app.tabs[0], short)
    );
    assert_eq!(long_rect.width, 32);
    assert!(text_at(&frame, short_rect).contains(short));
    assert!(text_at(&frame, hits.tabs[2].1).contains(FILES[2]));

    let wider = Rect { width: 181, ..wide };
    let wider_hits = TabBarHits::new(&app, wider);
    assert_centered(&app, wider, &wider_hits);
    assert_eq!(wider_hits.tab_widths, hits.tab_widths);
    assert!(wider_hits.tabs[0].1.x > short_rect.x);

    let hits = TabBarHits::new(&app, narrow);
    assert_eq!(hits.tabs.len(), 3);
    assert_centered(&app, narrow, &hits);
    assert!(hits.left.is_empty() && hits.right.is_empty());
    super::scroll_strip_by(&mut app, narrow, 0, isize::MAX);
    assert!(app.tab_scroll_manual_anchor.is_none());

    app.tabs.extend(extra_tabs);
    let overflow = TabBarHits::new(&app, narrow);
    assert!(overflow.tabs.len() < FILES.len());
    assert!(!overflow.right.is_empty() && overflow.left.is_empty());
    assert_centered(&app, narrow, &overflow);
    super::scroll_strip_by(&mut app, narrow, 0, isize::MAX);
    let end = TabBarHits::new(&app, narrow);
    assert!(!end.left.is_empty() && end.right.is_empty());
    assert_eq!(end.tabs.last().unwrap().0, FILES.len() - 1);
    assert_centered(&app, narrow, &end);

    app.tabs.truncate(3);
    let restored = TabBarHits::new(&app, narrow);
    assert_eq!(restored.tabs, hits.tabs);
    assert!(restored.left.is_empty() && restored.right.is_empty());
}

#[test]
fn dock_tab_alignment_moves_only_the_spare_space() {
    let mut app = app_with_tabs(260);
    let area = app.tab_bar_area.unwrap();
    let plain = TabBarHits::new(&app, area);
    app.set_dock_tab_alignment(Left);
    assert_eq!(TabBarHits::new(&app, area).tabs, plain.tabs);

    app.set_dock_style_tabs(true);
    let left = TabBarHits::new(&app, area);
    let start = area.x + crate::ui_desks::controls(&app, area, 0).width;
    assert_eq!(left.tabs[0].1.x, start);
    assert!(left.tabs.last().unwrap().1.right() < left.new_tab.x);
    assert_eq!(left.after_tabs.x, left.tabs.last().unwrap().1.right());
    let now = Instant::now();
    mouse(&mut app, MouseEventKind::Moved, start + 1, area.y);
    paint(&app, 0, area, now);
    let frame = paint(&app, 0, area, now + Duration::from_millis(180));
    let expanded = TabBarHits::new(&app, area).tabs[0].1;
    assert_eq!(expanded.x, start);
    assert!(expanded.width > left.tabs[0].1.width);
    assert!(text_at(&frame, expanded).contains(FILES[0]));

    app.set_dock_tab_alignment(Center);
    let center = TabBarHits::new(&app, area);
    assert_centered(&app, area, &center);
    assert!(center.tabs[0].1.x > start);
    assert_eq!(center.tab_widths, left.tab_widths);
    assert_eq!(center.new_tab, left.new_tab);

    let narrow = Rect { width: 50, ..area };
    super::scroll_strip_by(&mut app, narrow, 0, 12);
    let scrolled = TabBarHits::new(&app, narrow);
    assert!(!scrolled.left.is_empty() && !scrolled.right.is_empty());
    app.set_dock_tab_alignment(Left);
    assert_eq!(TabBarHits::new(&app, narrow).tabs, scrolled.tabs);
}

#[test]
fn left_dock_magnifies_in_both_directions_and_returns_to_the_left_edge() {
    let mut app = app_with_tabs(320);
    app.set_dock_tab_alignment(Left);
    app.set_dock_style_tabs(true);
    let area = app.tab_bar_area.unwrap();
    for title in [
        FILES[3],
        "database_connection_configuration_for_local_testing.rs",
    ] {
        app.tabs[3].editor.file_path = Some(app.explorer.root.join(title));
        let now = Instant::now();
        let base = TabBarHits::new(&app, area);
        let tab = base.tabs[3].1;
        let column = tab.x + tab.width / 2;
        mouse(&mut app, MouseEventKind::Moved, column, area.y);
        paint(&app, 0, area, now);
        for ms in [40, 90, 180] {
            let frame = paint(&app, 0, area, now + Duration::from_millis(ms));
            let hits = TabBarHits::new(&app, area);
            let (index, rect, close) = hits.tab_at(column).unwrap();
            assert_eq!(index, 3);
            assert!(!TabBarHits::contains(close, column));
            assert_eq!(hits.tabs[0].1.x, base.tabs[0].1.x);
            assert!(hits.tabs[2].1.x < base.tabs[2].1.x);
            assert!(hits.tabs[4].1.x > base.tabs[4].1.x);
            assert!(rect.x < tab.x && rect.right() > tab.right());
            assert!((tab.x - rect.x).abs_diff(rect.right() - tab.right()) <= 1);
            assert_eq!(hits.new_tab, base.new_tab);
            assert_eq!(hits.after_tabs.x, hits.tabs.last().unwrap().1.right());
            assert!(
                hits.tabs
                    .windows(2)
                    .all(|pair| pair[0].1.right() == pair[1].1.x)
            );
            if ms == 180 {
                assert!(text_at(&frame, rect).contains(title));
            }
        }
        mouse(&mut app, MouseEventKind::Moved, column, area.bottom());
        paint(&app, 0, area, now + Duration::from_millis(200));
        paint(&app, 0, area, now + Duration::from_millis(410));
        assert_eq!(TabBarHits::new(&app, area).tabs, base.tabs);
    }
}

#[test]
fn filled_and_scrolling_docks_animate_identically_for_both_alignments() {
    for (width, scroll) in [(120, 0), (50, 12)] {
        let mut app = app_with_tabs(width);
        app.set_dock_style_tabs(true);
        let area = app.tab_bar_area.unwrap();
        super::scroll_strip_by(&mut app, area, 0, scroll);
        let base = TabBarHits::new(&app, area);
        assert_centered(&app, area, &base);
        assert_eq!(
            base.tabs.last().unwrap().1.right() + base.right.width,
            base.new_tab.x
        );
        let tab = base.tabs[base.tabs.len() / 2].1;
        let column = tab.x + 1;
        let mut frames = |alignment| {
            app.set_dock_tab_alignment(alignment);
            let now = Instant::now();
            mouse(&mut app, MouseEventKind::Moved, column, area.y);
            [0, 40, 90, 180].map(|ms| {
                paint(&app, 0, area, now + Duration::from_millis(ms));
                let hits = TabBarHits::new(&app, area);
                (
                    hits.tabs,
                    hits.tab_clips,
                    hits.left,
                    hits.right,
                    hits.new_tab,
                )
            })
        };
        let center = frames(Center);
        assert_ne!(center[0].0, center[3].0);
        assert_eq!(frames(Left), center);
    }
}

#[test]
fn dock_tabs_can_exceed_the_resting_cap_on_hover_and_stay_centered() {
    let mut app = app_with_tabs(159);
    app.tabs.truncate(3);
    let title = "authentication_provider_configuration_for_local_testing.rs";
    app.tabs[1].editor.file_path = Some(app.explorer.root.join(title));
    app.set_dock_style_tabs(true);
    let area = app.tab_bar_area.unwrap();
    let start = Instant::now();
    let resting = TabBarHits::new(&app, area);
    let (_, target, _) = resting.tabs[1];
    assert_eq!(target.width, 32);
    let column = target.x + 1;
    mouse(&mut app, MouseEventKind::Moved, column, area.y);
    paint(&app, 0, area, start);

    for elapsed in [16, 48, 96, 180] {
        let frame = paint(&app, 0, area, start + Duration::from_millis(elapsed));
        let hits = TabBarHits::new(&app, area);
        assert_centered(&app, area, &hits);
        assert_eq!(hits.new_tab, resting.new_tab);
        assert!(hits.left.is_empty() && hits.right.is_empty());
        assert_eq!(hits.tabs[0].1.width, resting.tabs[0].1.width);
        assert_eq!(hits.tabs[2].1.width, resting.tabs[2].1.width);
        let (index, rect, close) = hits.tab_at(column).unwrap();
        assert_eq!(index, 1);
        assert!(!TabBarHits::contains(close, column));
        if elapsed == 180 {
            assert!(rect.width > target.width);
            assert!(text_at(&frame, rect).contains(title));
        }
    }

    mouse(&mut app, MouseEventKind::Moved, area.x, area.y);
    paint(&app, 0, area, start + Duration::from_millis(200));
    let hits = TabBarHits::new(&app, area);
    assert!(hits.tab_at(area.x).is_none());
    paint(&app, 0, area, start + Duration::from_millis(410));
    assert_eq!(TabBarHits::new(&app, area).tabs, resting.tabs);
}

#[test]
fn dock_tabs_keep_readable_titles_still_during_hover_and_release() {
    // Five and seven cells of growth put the two edges on different rounding steps.
    for (name, width) in [("settings.rs", 151), ("editor_workspace.rs", 152)] {
        let mut app = app_with_tabs(width);
        app.tabs.truncate(3);
        for (tab, title) in app.tabs.iter_mut().zip(["lib.rs", name, "run.rs"]) {
            tab.editor.file_path = Some(app.explorer.root.join(title));
        }
        app.set_dock_style_tabs(true);
        let area = app.tab_bar_area.unwrap();
        for alignment in [Center, Left] {
            app.set_dock_tab_alignment(alignment);
            let now = Instant::now();
            let resting = TabBarHits::new(&app, area).tabs[1].1;
            let label = Rect {
                width: resting.width - super::tab_trailing_padding(&app.tabs[1]).len() as u16,
                ..resting
            };
            let text = text_at(&paint(&app, 0, area, now), label);
            assert!(text.contains(name));
            let column = resting.x + 1;
            for (offset, row) in [(0, area.y), (200, area.bottom())] {
                mouse(&mut app, MouseEventKind::Moved, column, row);
                for elapsed in (0..=200).step_by(8) {
                    let frame = paint(&app, 0, area, now + Duration::from_millis(offset + elapsed));
                    assert_eq!(
                        text_at(&frame, label),
                        text,
                        "{alignment:?} {name} at {} ms",
                        offset + elapsed
                    );
                }
                let rect = TabBarHits::new(&app, area).tabs[1].1;
                if row == area.y {
                    assert!(rect.width > resting.width);
                } else {
                    assert_eq!(rect, resting);
                }
            }
        }
    }
}

#[test]
fn dock_tabs_magnify_readable_titles_and_keep_neighbors_compact() {
    use ratatui::style::Color;

    let mut app = app_with_tabs(150);
    app.tabs.truncate(3);
    for (tab, name) in app.tabs.iter_mut().zip(["main.rs", "menu.rs", "state.rs"]) {
        tab.editor.file_path = Some(app.explorer.root.join(name));
    }
    app.set_dock_style_tabs(true);
    app.colors.bg_tab_inactive = Color::Rgb(28, 29, 30);
    app.colors.ui.bg_tab_hover = Color::Rgb(76, 99, 110);
    app.colors.gradients.bg_tabbar.end = app.colors.gradients.bg_tabbar.start;
    let area = app.tab_bar_area.unwrap();
    let breadcrumb = Rect::new(area.x, area.bottom(), area.width, 1);
    let draw = |app: &mut App, now| paint_with_breadcrumb(app, area, now);
    let start = Instant::now();
    let resting_frame = draw(&mut app, start);
    let resting = TabBarHits::new(&app, area);
    let tab = resting.tabs[1].1;
    let resting_neighbor = resting.tabs[2].1;
    let prefix = Rect::new(area.x, breadcrumb.y, resting.tabs[0].1.x - area.x, 1);
    assert!(text_at(&resting_frame, prefix).contains("main.rs"));

    let column = tab.x + 1;
    mouse(&mut app, MouseEventKind::Moved, column, area.y);
    draw(&mut app, start);
    assert!(dock_next_wait(&app, start).is_some());
    let first = draw(&mut app, start + Duration::from_millis(24));
    let hits = TabBarHits::new(&app, area);
    assert_centered(&app, area, &hits);
    let (index, growing, close) = hits.tab_at(column).unwrap();
    assert_eq!(index, 1);
    assert!(!TabBarHits::contains(close, column));
    assert!(growing.width > tab.width);
    assert_eq!(hits.tabs[0].1.width, resting.tabs[0].1.width);
    assert_eq!(hits.tabs[2].1.width, resting_neighbor.width);
    assert!((0.0..1.0).contains(&hits.dock_visuals[1].emphasis.depth));
    assert!((0.0..0.18).contains(&hits.dock_visuals[2].emphasis.nearby));
    assert_ne!(
        first[(growing.x, area.y)].bg,
        resting_frame[(tab.x, area.y)].bg
    );
    assert_ne!(first[(growing.x, area.y)].bg, app.colors.ui.bg_tab_hover);
    assert_eq!(
        first[(growing.x + growing.width / 2, breadcrumb.y)].symbol(),
        "▔"
    );

    let settled = start + Duration::from_millis(180);
    let full = draw(&mut app, settled);
    let hits = TabBarHits::new(&app, area);
    assert_centered(&app, area, &hits);
    assert_eq!(hits.new_tab, resting.new_tab);
    let (index, magnified, close) = hits.tab_at(column).unwrap();
    assert_eq!(index, 1);
    assert!(magnified.width > growing.width);
    assert!(magnified.x < tab.x && magnified.right() > tab.right());
    assert!(text_at(&full, magnified).contains("menu.rs"));
    assert_eq!(full[(close.x, close.y)].symbol(), "×");
    let neighbor = hits.tabs[2].1;
    assert_eq!(hits.tabs[0].1.width, resting.tabs[0].1.width);
    assert_eq!(neighbor.width, resting_neighbor.width);
    assert!(neighbor.x > resting_neighbor.x);
    assert_eq!(full[(magnified.x, area.y)].bg, app.colors.ui.bg_tab_hover);
    assert_ne!(
        full[(neighbor.x, area.y)].bg,
        resting_frame[(resting_neighbor.x, area.y)].bg
    );
    assert_eq!(
        full[(magnified.x + magnified.width / 2, breadcrumb.y)].symbol(),
        "▀"
    );
    assert_eq!(full[(neighbor.x + 3, breadcrumb.y)].symbol(), " ");
    assert_eq!(text_at(&full, prefix), text_at(&resting_frame, prefix));
    assert_eq!(
        text_at(
            &full,
            Rect {
                y: breadcrumb.bottom(),
                ..breadcrumb
            }
        ),
        " ".repeat(usize::from(breadcrumb.width))
    );
    assert_eq!(dock_next_wait(&app, settled), None);

    mouse(&mut app, MouseEventKind::Moved, neighbor.x + 1, area.y);
    draw(&mut app, settled);
    let retargeted = settled + Duration::from_millis(40);
    draw(&mut app, retargeted);
    let hits = TabBarHits::new(&app, area);
    assert_centered(&app, area, &hits);
    assert_eq!(hits.tab_at(neighbor.x + 1).unwrap().0, 2);
    assert!(hits.tabs[1].1.width < magnified.width);
    assert!(hits.tabs[2].1.width > neighbor.width);
    for &index in &[1, 2] {
        let depth = hits.dock_visuals[index].emphasis.depth;
        assert!(depth > 0.0 && depth < 1.0);
    }

    mouse(
        &mut app,
        MouseEventKind::Moved,
        neighbor.x + 1,
        breadcrumb.bottom(),
    );
    draw(&mut app, retargeted);
    let end = retargeted + Duration::from_millis(200);
    let collapsed = draw(&mut app, end);
    assert_eq!(
        text_at(&collapsed, breadcrumb),
        text_at(&resting_frame, breadcrumb)
    );
    assert_eq!(TabBarHits::new(&app, area).tabs, resting.tabs);
    assert_eq!(dock_next_wait(&app, end), None);
}

#[test]
fn dock_tab_drop_tints_breadcrumb_text_without_replacing_glyphs() {
    use ratatui::style::Color;

    let mut app = app_with_tabs(140);
    app.tabs.truncate(2);
    let directory = "界x".repeat(36);
    app.tabs[0].editor.file_path = Some(app.explorer.root.join(directory).join("main.rs"));
    app.tabs[1].editor.file_path = Some(app.explorer.root.join("menu.rs"));
    app.set_dock_style_tabs(true);
    app.colors.ui.bg_breadcrumb = Color::Rgb(24, 27, 34);
    app.colors.ui.bg_tab_hover = Color::Rgb(76, 99, 110);
    let area = app.tab_bar_area.unwrap();
    let breadcrumb = Rect::new(area.x, area.bottom(), area.width, 1);
    let start = Instant::now();
    let resting = paint_with_breadcrumb(&mut app, area, start);
    let hovered = TabBarHits::new(&app, area).tabs[1].1;
    let wide_glyph = (hovered.x + 3..hovered.right() - 3)
        .find(|&x| resting[(x, breadcrumb.y)].symbol() == "界")
        .expect("a wide breadcrumb glyph lies under the tab");
    let sample = (wide_glyph, breadcrumb.y);

    mouse(&mut app, MouseEventKind::Moved, hovered.x + 1, area.y);
    paint_with_breadcrumb(&mut app, area, start);
    let fading = paint_with_breadcrumb(&mut app, area, start + Duration::from_millis(32));
    let settled = paint_with_breadcrumb(&mut app, area, start + Duration::from_millis(180));
    assert_eq!(text_at(&fading, breadcrumb), text_at(&resting, breadcrumb));
    assert_eq!(text_at(&settled, breadcrumb), text_at(&resting, breadcrumb));
    assert_ne!(fading[sample].bg, resting[sample].bg);
    assert_ne!(settled[sample].bg, fading[sample].bg);
    assert_eq!(
        settled[(area.x + 2, breadcrumb.y)].bg,
        resting[(area.x + 2, breadcrumb.y)].bg
    );

    mouse(
        &mut app,
        MouseEventKind::Moved,
        hovered.x + 1,
        breadcrumb.bottom(),
    );
    paint_with_breadcrumb(&mut app, area, start + Duration::from_millis(200));
    let collapsed = paint_with_breadcrumb(&mut app, area, start + Duration::from_millis(400));
    assert_eq!(collapsed[sample], resting[sample]);
}

#[test]
fn dock_tabs_preserve_distinguishing_filename_and_folder_fragments() {
    let pairs = [
        (
            [
                "pipeline_alpha_exact_same_end_test.rs",
                "pipeline_alpine_exact_same_end_test.rs",
            ],
            ["alpha", "alpine"],
        ),
        (
            [
                "server_common_suffix/settings_controller.rs",
                "client_common_suffix/settings_controller.rs",
            ],
            ["server", "client"],
        ),
    ];
    for (paths, fragments) in pairs {
        let mut app = app_with_tabs(54);
        app.tabs.truncate(paths.len());
        for (tab, path) in app.tabs.iter_mut().zip(paths) {
            tab.editor.file_path = Some(app.explorer.root.join(path));
        }
        app.set_dock_style_tabs(true);
        let area = app.tab_bar_area.unwrap();
        let start = Instant::now();
        let idle = paint(&app, 0, area, start);
        let hits = TabBarHits::new(&app, area);
        assert_eq!(hits.tabs.len(), paths.len());
        let label = |frame: &Buffer, rect| text_at(frame, rect).replace(' ', "");
        for &(index, rect, _) in &hits.tabs {
            let shown = label(&idle, rect);
            assert!(shown.contains(fragments[index]), "{shown:?}");
        }

        mouse(
            &mut app,
            MouseEventKind::Moved,
            hits.tabs[0].1.x + 1,
            area.y,
        );
        paint(&app, 0, area, start);
        for elapsed in [24, 80, 190] {
            let frame = paint(&app, 0, area, start + Duration::from_millis(elapsed));
            let hits = TabBarHits::new(&app, area);
            let hovered = label(&frame, hits.tabs[0].1);
            let other = label(&frame, hits.tabs[1].1);
            assert!(hovered.contains(fragments[0]), "{hovered:?}");
            assert_ne!(hovered, other);
        }
    }
}

#[test]
fn dock_tabs_show_clipped_titles_sooner_and_defer_readable_title_tooltips() {
    use super::{DOCK_TOOLTIP_DELAY, draw_tooltip_at, tab_tooltip_deadline};
    use crate::app_event_loop::TAB_TOOLTIP_DELAY;

    let long = format!(
        "cross_platform_{}client_configuration.rs",
        "backend_".repeat(10)
    );
    for (name, fits) in [(FILES[0], true), (long.as_str(), false)] {
        let mut app = app_with_tabs(50);
        app.tabs.truncate(1);
        app.tabs[0].editor.file_path = Some(app.explorer.root.join(name));
        app.set_dock_style_tabs(true);
        let area = app.tab_bar_area.unwrap();
        let rect = TabBarHits::new(&app, area).tabs[0].1;
        mouse(&mut app, MouseEventKind::Moved, rect.x + 1, area.y);
        let start = Instant::now();
        app.tab_tooltip_hover_start = Some(start);
        let fast = start + DOCK_TOOLTIP_DELAY;
        assert_eq!(tab_tooltip_deadline(&app), Some(fast));
        paint(&app, 0, area, start);
        paint(&app, 0, area, fast);

        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| draw_tooltip_at(frame, &mut app, fast - Duration::from_millis(1)))
            .unwrap();
        assert!(!app.tab_tooltip_shown);
        terminal
            .draw(|frame| draw_tooltip_at(frame, &mut app, fast))
            .unwrap();
        assert_eq!(app.tab_tooltip_shown, !fits);
        let normal = start + TAB_TOOLTIP_DELAY;
        assert_eq!(tab_tooltip_deadline(&app), fits.then_some(normal));
        if !fits {
            let wider = Rect { width: 180, ..area };
            app.tab_bar_area = Some(wider);
            app.mouse_col = TabBarHits::new(&app, wider).tabs[0].1.x + 1;
            let mut resized = Terminal::new(TestBackend::new(200, 16)).unwrap();
            resized
                .draw(|frame| {
                    draw_tab_bar_for_group(frame, &app, wider, 0, fast);
                    draw_tooltip_at(frame, &mut app, fast + Duration::from_millis(25));
                })
                .unwrap();
            let screen = resized.backend().buffer();
            assert!((wider.bottom()..screen.area.bottom()).any(|row| {
                text_at(screen, Rect::new(0, row, screen.area.width, 1)).contains("cross_platform_")
            }));
            app.tab_bar_area = Some(area);
            app.mouse_col = rect.x + 1;
        }
        terminal
            .draw(|frame| draw_tooltip_at(frame, &mut app, normal))
            .unwrap();
        assert!(app.tab_tooltip_shown);

        let close = TabBarHits::new(&app, area).tabs[0].2;
        mouse(&mut app, MouseEventKind::Moved, close.x, close.y);
        assert_eq!(tab_tooltip_deadline(&app), None);
        assert!(!app.tab_tooltip_shown);
    }
}

#[test]
fn dock_tabs_keep_their_alignment_during_repeated_hover_sweeps() {
    for (width, scroll, alignment) in [
        (260, 0, Center),
        (260, 0, Left),
        (120, 0, Center),
        (50, 0, Center),
        (50, 12, Center),
        (50, isize::MAX, Center),
    ] {
        let mut app = app_with_tabs(width);
        app.set_dock_tab_alignment(alignment);
        app.set_dock_style_tabs(true);
        let area = app.tab_bar_area.unwrap();
        super::scroll_strip_by(&mut app, area, 0, scroll);
        let mut now = Instant::now();
        paint(&app, 0, area, now);
        let base = TabBarHits::new(&app, area);
        let columns = base.tabs.first().unwrap().1.x..base.tabs.last().unwrap().1.right();
        let body = |hits: &TabBarHits, column| {
            hits.tab_at(column)
                .filter(|&(_, _, close)| !TabBarHits::contains(close, column))
                .map(|(index, _, _)| index)
        };
        let positions: Vec<_> = columns.clone().step_by(3).collect();
        for column in positions
            .iter()
            .chain(positions.iter().rev().skip(1))
            .cycle()
            .take(positions.len() * 4)
        {
            let before = TabBarHits::new(&app, area);
            mouse(&mut app, MouseEventKind::Moved, *column, area.y);
            paint(&app, 0, area, now);
            now += Duration::from_millis(24);
            paint(&app, 0, area, now);
            let hits = TabBarHits::new(&app, area);
            assert_eq!(hits.left, base.left);
            assert_eq!(hits.right, base.right);
            assert_eq!(hits.new_tab, base.new_tab);
            if let Some(target) = body(&before, *column) {
                assert_eq!(body(&hits, *column), Some(target));
            }
            match alignment {
                Center => assert_centered(&app, area, &hits),
                Left => assert_eq!(hits.tabs[0].1.x, base.tabs[0].1.x),
            }
        }

        let swept = TabBarHits::new(&app, area);
        let same_target = columns
            .clone()
            .find(|&col| body(&base, col).is_some_and(|index| body(&swept, col) == Some(index)))
            .unwrap();
        mouse(&mut app, MouseEventKind::Moved, same_target, area.y);
        paint(&app, 0, area, now);
        now += Duration::from_millis(200);
        paint(&app, 0, area, now);
        let after_sweep = TabBarHits::new(&app, area);
        mouse(&mut app, MouseEventKind::Moved, same_target, area.bottom());
        paint(&app, 0, area, now);
        now += Duration::from_millis(200);
        paint(&app, 0, area, now);
        assert_eq!(TabBarHits::new(&app, area).tabs, base.tabs);
        mouse(&mut app, MouseEventKind::Moved, same_target, area.y);
        paint(&app, 0, area, now);
        paint(&app, 0, area, now + Duration::from_millis(200));
        assert_eq!(TabBarHits::new(&app, area).tabs, after_sweep.tabs);
    }
}

#[test]
fn dock_tabs_ease_to_full_title_and_back_with_stable_hover_and_controls() {
    let mut app = app_with_tabs(120);
    let area = app.tab_bar_area.unwrap();
    let start = Instant::now();
    app.ensure_active_tab_visible();
    let normal = paint(&app, 0, area, start);
    let normal_hits = TabBarHits::new(&app, area);
    assert!(text_at(&normal, normal_hits.tabs[0].1).contains(FILES[0]));
    assert!(normal_hits.tabs.len() < FILES.len());

    app.set_dock_style_tabs(true);
    let idle = paint(&app, 0, area, start);
    let compact = TabBarHits::new(&app, area);
    assert_eq!(compact.tabs.len(), FILES.len());
    assert!(!text_at(&idle, compact.tabs[2].1).contains(FILES[2]));
    assert_eq!(dock_next_wait(&app, start), None);

    let col = compact.tabs[2].1.x + 1;
    mouse(&mut app, MouseEventKind::Moved, col, area.y);
    paint(&app, 0, area, start);
    assert_eq!(TabBarHits::new(&app, area).tabs, compact.tabs);
    assert!(dock_next_wait(&app, start).is_some());
    app.rendering_animation_frame = true;

    let mut previous_width = compact.tabs[2].1.width;
    for elapsed in [16, 40, 85, 180] {
        let frame = paint(&app, 0, area, start + Duration::from_millis(elapsed));
        let hits = TabBarHits::new(&app, area);
        let (index, rect, close) = hits.tab_at(col).unwrap();
        assert_eq!(index, 2);
        assert!(!TabBarHits::contains(close, col));
        assert!(rect.width > previous_width);
        assert_eq!(frame[(close.x, close.y)].symbol(), "×");
        assert_eq!(hits.new_tab, compact.new_tab);
        assert_eq!(hits.right, compact.right);
        for (&(other, rect, _), &(_, resting, _)) in hits.tabs.iter().zip(&compact.tabs) {
            if other != 2 {
                assert!(rect.width <= resting.width);
            }
        }
        if elapsed == 180 {
            assert!(text_at(&frame, rect).contains(FILES[2]));
        }
        assert_centered(&app, area, &hits);
        previous_width = rect.width;
    }
    assert_eq!(
        dock_next_wait(&app, start + Duration::from_millis(180)),
        None
    );

    mouse(&mut app, MouseEventKind::Moved, col, area.bottom());
    paint(&app, 0, area, start + Duration::from_millis(200));
    paint(&app, 0, area, start + Duration::from_millis(260));
    let shrinking = TabBarHits::new(&app, area).tabs[2].1.width;
    assert!(compact.tabs[2].1.width < shrinking && shrinking < previous_width);
    let settled = paint(&app, 0, area, start + Duration::from_millis(400));
    assert_eq!(text_at(&settled, area), text_at(&idle, area));
    assert_eq!(TabBarHits::new(&app, area).tabs, compact.tabs);
    assert_eq!(
        dock_next_wait(&app, start + Duration::from_millis(400)),
        None
    );
}

#[test]
fn dock_tabs_retarget_from_the_painted_frame_and_keep_close_buttons_clickable() {
    let mut app = app_with_tabs(120);
    app.set_dock_style_tabs(true);
    let area = app.tab_bar_area.unwrap();
    let start = Instant::now();
    let compact = TabBarHits::new(&app, area);

    mouse(
        &mut app,
        MouseEventKind::Moved,
        compact.tabs[1].1.x + 1,
        area.y,
    );
    paint(&app, 0, area, start);
    paint(&app, 0, area, start + Duration::from_millis(40));
    let moving = TabBarHits::new(&app, area);
    let column = moving.tabs[2].1.x + 1;
    mouse(&mut app, MouseEventKind::Moved, column, area.y);
    paint(&app, 0, area, start + Duration::from_millis(45));
    assert_eq!(TabBarHits::new(&app, area).tabs, moving.tabs);
    let frame = paint(&app, 0, area, start + Duration::from_millis(95));
    let current = TabBarHits::new(&app, area);
    let (index, rect, close) = current.tab_at(column).unwrap();
    assert_eq!(index, 2);
    assert!(rect.width > moving.tabs[2].1.width);
    assert_eq!(frame[(close.x, close.y)].symbol(), "×");

    mouse(&mut app, MouseEventKind::Moved, close.x, area.y);
    paint(&app, 0, area, start + Duration::from_millis(110));
    paint(&app, 0, area, start + Duration::from_millis(340));
    assert_eq!(TabBarHits::new(&app, area).tabs, current.tabs);
    assert_eq!(
        dock_next_wait(&app, start + Duration::from_millis(340)),
        None
    );
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        close.x,
        area.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        close.x,
        area.y,
    );
    assert_eq!(app.tabs.len(), FILES.len() - 1);
    assert!(
        !app.tabs
            .iter()
            .any(|tab| tab.editor.file_display_name() == FILES[2])
    );
}

#[test]
fn dock_tabs_keep_a_tab_at_the_clipped_edge_selectable_while_magnified() {
    let mut app = app_with_tabs(35);
    app.set_dock_style_tabs(true);
    let area = app.tab_bar_area.unwrap();
    let start = Instant::now();
    paint(&app, 0, area, start);
    let compact = TabBarHits::new(&app, area);
    assert!(!compact.right.is_empty());
    let column = compact.right.x - 1;
    let (target, _, close) = compact.tab_at(column).unwrap();
    assert!(!TabBarHits::contains(close, column));
    mouse(&mut app, MouseEventKind::Moved, column, area.y);
    paint(&app, 0, area, start);
    for elapsed in [16, 62, 120, 200] {
        paint(&app, 0, area, start + Duration::from_millis(elapsed));
        let hits = TabBarHits::new(&app, area);
        let (index, _, close) = hits.tab_at(column).unwrap();
        assert_eq!(index, target);
        assert!(!TabBarHits::contains(close, column));
        assert_eq!(hits.right, compact.right);
        assert_eq!(hits.new_tab, compact.new_tab);
    }
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        column,
        area.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        column,
        area.y,
    );
    assert_eq!(app.active_tab, target);
    assert_eq!(app.tabs.len(), FILES.len());

    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        compact.right.x,
        area.y,
    );
    assert!(super::strip_scroll_position(&app, 0).unwrap().columns > 0);
    paint(&app, 0, area, start + Duration::from_millis(220));
    let scrolled = TabBarHits::new(&app, area);
    assert_eq!(scrolled.new_tab, compact.new_tab);
    assert!(!scrolled.left.is_empty());
}

#[test]
fn dock_tabs_return_to_rest_after_releasing_a_press_outside_the_row() {
    let mut app = app_with_tabs(120);
    app.set_dock_style_tabs(true);
    let area = app.tab_bar_area.unwrap();
    let start = Instant::now();
    let resting = TabBarHits::new(&app, area);
    let column = resting.tabs[1].1.x + 1;

    mouse(&mut app, MouseEventKind::Moved, column, area.y);
    paint(&app, 0, area, start);
    paint(&app, 0, area, start + Duration::from_millis(60));
    assert_ne!(TabBarHits::new(&app, area).tabs, resting.tabs);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        column,
        area.y,
    );
    paint(&app, 0, area, start + Duration::from_millis(80));

    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        column,
        area.bottom(),
    );
    paint(&app, 0, area, start + Duration::from_millis(90));
    paint(&app, 0, area, start + Duration::from_millis(300));
    assert_eq!(TabBarHits::new(&app, area).tabs, resting.tabs);
}

#[test]
fn dock_tabs_hold_geometry_on_press_and_allow_dragging_to_reorder() {
    let mut app = app_with_tabs(120);
    app.set_dock_style_tabs(true);
    let area = app.tab_bar_area.unwrap();
    let start = Instant::now();
    let initial = TabBarHits::new(&app, area);
    let column = initial.tabs[1].1.x + 1;
    let dragged = app.tabs[1].editor.navigation_id;

    mouse(&mut app, MouseEventKind::Moved, column, area.y);
    paint(&app, 0, area, start);
    paint(&app, 0, area, start + Duration::from_millis(32));
    let moving = TabBarHits::new(&app, area);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        column,
        area.y,
    );
    paint(&app, 0, area, start + Duration::from_millis(220));
    assert_eq!(TabBarHits::new(&app, area).tabs, moving.tabs);
    assert_eq!(app.tabs[app.active_tab].editor.navigation_id, dragged);
    assert_eq!(
        dock_next_wait(&app, start + Duration::from_millis(220)),
        None
    );

    let neighbor = moving.tabs[2].1;
    let destination = neighbor.x + neighbor.width / 2;
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        destination,
        area.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        destination,
        area.y,
    );
    assert_eq!(app.tabs[2].editor.navigation_id, dragged);
    assert_eq!(app.tabs.len(), FILES.len());
}

#[test]
fn dock_tabs_magnify_an_unfocused_split_with_a_wrapped_title_tooltip() {
    let mut app = app_with_tabs(90);
    let long = format!("日本語_{}last.rs", "x".repeat(65));
    app.tabs[1].editor.file_path = Some(app.explorer.root.join(&long));
    let left = app.active_group;
    app.create_split_group_dir(0, crate::app::SplitDirection::Horizontal);
    let focused = app.active_group;
    assert_ne!(left, focused);
    app.set_dock_style_tabs(true);
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let area = app.groups[left].tab_bar_area.unwrap();
    let compact = TabBarHits::for_group(&app, area, left);
    let (index, rect, _) = compact.tabs[0];
    assert_eq!(
        app.groups[left].tabs[index].editor.file_display_name(),
        long
    );
    mouse(&mut app, MouseEventKind::Moved, rect.x + 1, area.y);
    assert_eq!(app.tab_tooltip_group, Some(left));

    let start = Instant::now();
    paint(&app, left, area, start);
    let frame = paint(&app, left, area, start + Duration::from_millis(180));
    let hits = TabBarHits::for_group(&app, area, left);
    let (target, magnified, _) = hits.tab_at(rect.x + 1).unwrap();
    assert_eq!(target, index);
    assert!(magnified.width > rect.width);
    let label = text_at(&frame, magnified).replace(' ', "");
    assert!(label.contains('日') && label.contains('…'), "{label:?}");
    assert!(hits.tabs.iter().any(|(i, _, _)| *i != index));
    assert_eq!(app.active_group, focused);

    app.tab_tooltip_hover_start = Some(start - Duration::from_secs(1));
    terminal
        .draw(|frame| super::draw_tooltip(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let tooltip: String = (area.bottom()..buffer.area.bottom())
        .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].symbol()))
        .filter(|cell| !matches!(*cell, " " | "│"))
        .collect();
    assert!(app.tab_tooltip_shown);
    assert!(tooltip.contains(&long), "{tooltip:?}");
}
