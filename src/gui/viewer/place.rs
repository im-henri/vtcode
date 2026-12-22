//! Keeps menus and other popups on the local screen. The remote display is
//! larger than most monitors, so on their own apps would open menus past the
//! edge of the monitor.
use super::*;
use winit::monitor::MonitorHandle;

type Point = (i32, i32);

// Corrections allowed after each local move or resize, so that an app that
// insists on its own position doesn't end up in an endless exchange.
const CORRECTIONS: u8 = 4;

#[derive(Default)]
pub(super) struct Placement {
    sent: Option<Point>,
    corrections: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn new(at: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> Self {
        Self {
            x: at.x,
            y: at.y,
            w: size.width as i32,
            h: size.height as i32,
        }
    }

    fn contains(&self, (x, y): Point) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }

    // Ignores a border of a few pixels, as maximized windows can have on the
    // next monitor.
    fn covers_part_of(&self, other: &Rect) -> bool {
        let shared = |a: i32, aw: i32, b: i32, bw: i32| {
            (a + aw).min(b + bw) - a.max(b) >= 16.min(aw).min(bw).max(1)
        };
        shared(self.x, self.w, other.x, other.w) && shared(self.y, self.h, other.y, other.h)
    }

    // Move a popup by as little as possible. One that is too large keeps its
    // top left corner visible.
    fn keep(&self, (x, y): Point, (w, h): (u32, u32)) -> Point {
        let axis = |at: i32, size: u32, start: i32, span: i32| {
            at.min(start.saturating_add(span).saturating_sub_unsigned(size))
                .max(start)
        };
        (axis(x, w, self.x, self.w), axis(y, h, self.y, self.h))
    }
}

// Where a window belongs on the remote display, so that the right and bottom
// edges of the display are as far away as those of the monitor. Apps then
// flip or move their own menus in time.
fn remote_position(at: Point, screen: Rect, zoom: f32, size: (u16, u16)) -> Point {
    let axis = |at: i32, end: i32, size: u16, display: u32| {
        let display = display as i32;
        let distance = ((end - at) as f32 / zoom).round() as i32;
        (display - distance).clamp(0, (display - i32::from(size)).max(0))
    };
    (
        axis(at.0, screen.x + screen.w, size.0, zoom::REMOTE.0),
        axis(at.1, screen.y + screen.h, size.1, zoom::REMOTE.1),
    )
}

// Apps park helper windows outside of the display. Those must stay hidden.
fn parked(info: &Window) -> bool {
    let outside = |at: i16, size: u16, display: u32| {
        let at = i32::from(at);
        at + i32::from(size) <= 0 || at >= display as i32
    };
    outside(info.x, info.w, zoom::REMOTE.0) || outside(info.y, info.h, zoom::REMOTE.1)
}

fn bounds(monitor: &MonitorHandle, fullscreen: bool) -> Rect {
    let (at, size) = if fullscreen {
        // The taskbar is hidden.
        (monitor.position(), monitor.size())
    } else {
        monitor_bounds(monitor)
    };
    Rect::new(at, size)
}

impl Viewer {
    // Popups keep their remote offset from the owner, at the owner's scale,
    // unless that would put them past the edge of the screen.
    pub(super) fn popup_position(&self, info: &Window) -> Option<PhysicalPosition<i32>> {
        let p = self.windows.get(&info.parent?)?;
        let orig = p.window.inner_position().ok()?;
        let offset =
            |a: i16, b: i16| ((i32::from(a) - i32::from(b)) as f32 * p.zoom).round() as i32;
        let mut at = (
            orig.x + offset(info.x, p.info.x),
            orig.y + offset(info.y, p.info.y),
        );
        if !parked(info)
            && let Some(screen) = self.popup_screen(p, orig, at)
        {
            at = screen.keep(at, zoom::local((info.w, info.h), p.zoom));
        }
        Some(PhysicalPosition::new(at.0, at.1))
    }

    // An owner across two monitors can open a menu on either of them.
    fn popup_screen(&self, owner: &Local, orig: PhysicalPosition<i32>, at: Point) -> Option<Rect> {
        let area = Rect::new(orig, owner.window.inner_size());
        let monitor = owner
            .window
            .available_monitors()
            .find(|m| {
                let screen = Rect::new(m.position(), m.size());
                screen.contains(at) && screen.covers_part_of(&area)
            })
            .or_else(|| owner.window.current_monitor())?;
        // The owner of a submenu is a menu, which is never full screen.
        let mut top = Some(owner);
        let mut fullscreen = false;
        for _ in 0..16 {
            let Some(w) = top else { break };
            fullscreen |= w.window.fullscreen().is_some();
            top = w.info.parent.and_then(|id| self.windows.get(&id));
        }
        Some(bounds(&monitor, fullscreen))
    }

    /// Match a window's distance from the screen edges on the remote display.
    /// `moved` is set for local changes, and not when the app or a finished
    /// resize changed the remote window.
    pub(super) fn align(&mut self, id: u32, moved: bool) {
        let Some(w) = self.windows.get_mut(&id) else {
            return;
        };
        // Minimized windows are moved far away.
        let size = w.window.inner_size();
        if w.info.popup
            || !w.shown
            || size.width == 0
            || size.height == 0
            || w.window.is_minimized().unwrap_or(false)
        {
            return;
        }
        let (Ok(at), Some(monitor)) = (w.window.inner_position(), w.window.current_monitor())
        else {
            return;
        };
        let screen = bounds(&monitor, w.window.fullscreen().is_some());
        let target = remote_position((at.x, at.y), screen, w.zoom, (w.info.w, w.info.h));
        if moved {
            w.placement.corrections = CORRECTIONS;
        }
        let current = (i32::from(w.info.x), i32::from(w.info.y));
        if current == target && w.placement.sent == Some(target) {
            return;
        }
        if !moved {
            let Some(left) = w.placement.corrections.checked_sub(1) else {
                return;
            };
            w.placement.corrections = left;
        }
        w.placement.sent = Some(target);
        self.send(Input::Move(id, target.0, target.1));
    }
}

#[test]
fn remote_gui_popups_move_back_onto_the_screen_only_when_needed() {
    let screen = Rect {
        x: -1920,
        y: 40,
        w: 1920,
        h: 1000,
    };
    let menu = (300, 400);
    assert_eq!(screen.keep((-1000, 200), menu), (-1000, 200));
    // Past the right and bottom edges, then the left and top edges.
    assert_eq!(screen.keep((-100, 900), menu), (-300, 640));
    assert_eq!(screen.keep((-2000, 0), menu), (-1920, 40));
    // Exactly in the corner.
    assert_eq!(screen.keep((-300, 640), menu), (-300, 640));
    // Too large for the screen.
    assert_eq!(screen.keep((-100, 900), (2500, 1200)), (-1920, 40));
}

#[test]
fn remote_gui_windows_are_as_far_from_the_remote_edges_as_from_the_local_ones() {
    let screen = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1040,
    };
    // A maximized window touches the edges of the remote display.
    assert_eq!(
        remote_position((0, 0), screen, 1., (1920, 1040)),
        (1920, 1120)
    );
    // 520 and 340 pixels are left beside and below this one.
    let (x, y) = remote_position((600, 100), screen, 1., (800, 600));
    assert_eq!((3840 - x - 800, 2160 - y - 600), (520, 340));
    // At 200% the app has half as many of its own pixels left.
    let (x, y) = remote_position((600, 100), screen, 2., (400, 300));
    assert_eq!((3840 - x - 400, 2160 - y - 300), (260, 170));
    // The whole window stays on the remote display, where it can be clicked.
    assert_eq!(
        remote_position((1800, 900), screen, 1., (800, 600)),
        (3040, 1560)
    );
    let wide = Rect { w: 5120, ..screen };
    assert_eq!(remote_position((0, 0), wide, 1., (800, 600)), (0, 1120));
    // Only the distance matters on other monitors.
    let left = Rect { x: -1920, ..screen };
    assert_eq!(
        remote_position((-1320, 100), left, 1., (800, 600)),
        remote_position((600, 100), screen, 1., (800, 600))
    );
}

#[test]
fn remote_gui_parked_helper_windows_and_monitor_borders_are_ignored() {
    let at = |x, y| Window {
        id: 1,
        title: String::new(),
        x,
        y,
        w: 100,
        h: 50,
        popup: true,
        parent: None,
        app: None,
    };
    assert!(parked(&at(-100, 10)));
    assert!(parked(&at(10, -200)));
    assert!(parked(&at(3840, 10)));
    assert!(!parked(&at(-99, 10)));
    assert!(!parked(&at(3800, 2150)));
    let screen = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    let window = |x| Rect { x, ..screen };
    assert!(!screen.covers_part_of(&window(1912)));
    assert!(screen.covers_part_of(&window(1800)));
    assert!(screen.contains((1919, 0)) && !screen.contains((1920, 0)));
}
