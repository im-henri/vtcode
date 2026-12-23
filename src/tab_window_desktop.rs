//! Screen-space tab drops on terminals that expose their top-level window.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

pub(super) type Host = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScreenPoint {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy)]
pub(crate) struct Drop {
    pub host: Option<Host>,
    pub point: ScreenPoint,
}

#[derive(Clone, Copy)]
pub(crate) struct Press {
    pub host: Host,
    point: ScreenPoint,
    time: Instant,
}

struct Gesture {
    press: Press,
    release: Option<Drop>,
    armed: bool,
}

#[derive(Default)]
pub(crate) struct Tracker(Mutex<Option<Gesture>>);

pub(crate) enum Release {
    Waiting,
    Cancelled,
    Dropped(Drop),
}

impl Tracker {
    pub(super) fn observe(&self, pressed: bool, sample: Drop, wake: &crate::background::UiWake) {
        let Ok(mut gesture) = self.0.try_lock() else {
            return;
        };
        if pressed {
            let previously_armed = gesture.as_ref().is_some_and(|value| value.armed);
            *gesture = sample.host.map(|host| Gesture {
                press: Press {
                    host,
                    point: sample.point,
                    time: Instant::now(),
                },
                release: None,
                armed: false,
            });
            if previously_armed {
                wake.notify();
            }
        } else if let Some(gesture) = gesture.as_mut() {
            gesture.release = Some(sample);
            if gesture.armed {
                wake.notify();
            }
        }
    }

    pub(super) fn arm(&self) -> Option<Press> {
        let mut gesture = self.0.lock().ok()?;
        let gesture = gesture.as_mut()?;
        if gesture.armed || gesture.press.time.elapsed() > Duration::from_secs(2) {
            return None;
        }
        gesture.armed = true;
        Some(gesture.press)
    }

    pub(super) fn release(&self, press: Press) -> Release {
        let Ok(mut gesture) = self.0.lock() else {
            return Release::Cancelled;
        };
        let Some(value) = gesture
            .as_ref()
            .filter(|value| value.press.time == press.time)
        else {
            return Release::Cancelled;
        };
        let Some(drop) = value.release else {
            return Release::Waiting;
        };
        *gesture = None;
        let moved = press
            .point
            .x
            .abs_diff(drop.point.x)
            .max(press.point.y.abs_diff(drop.point.y));
        if drop.host == Some(press.host) || moved < 5 {
            Release::Cancelled
        } else {
            Release::Dropped(drop)
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        System::Console::GetConsoleWindow,
        UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON},
        UI::WindowsAndMessaging::{
            GA_ROOT, GA_ROOTOWNER, GetAncestor, GetCursorPos, GetForegroundWindow, GetWindowRect,
            IsWindowVisible, WM_LBUTTONDOWN, WM_LBUTTONUP, WindowFromPoint,
        },
    };

    pub(crate) fn foreground_host() -> Option<Host> {
        // SAFETY: read-only queries for the visible console or Terminal host.
        unsafe {
            let console = GetConsoleWindow();
            // Terminal owns an empty stand-in window for each console, which
            // counts as visible. Its owner is the window that people see.
            let owner = GetAncestor(console, GA_ROOTOWNER);
            if owner != console && crate::windows_mouse::terminal_window(owner as isize) != 0 {
                return Some(owner as Host);
            }
            let mut area = RECT::default();
            if !console.is_null()
                && IsWindowVisible(console) != 0
                && GetWindowRect(console, &mut area) != 0
                && area.right > area.left
            {
                return Some(console as Host);
            }
            let window = crate::windows_mouse::terminal_window(GetForegroundWindow() as isize);
            (window != 0).then_some(window as Host)
        }
    }

    fn host_at(point: POINT) -> Option<Host> {
        // SAFETY: the hook passes physical coordinates. Use the visible root
        // under the pointer so overlapping and snapped windows work correctly.
        let host = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
        (!host.is_null()).then_some(host as Host)
    }

    pub(crate) fn released_pointer() -> Option<Drop> {
        // A console may report Up before the hook's matching button event
        // reaches the workbench. Sample the desktop only at that boundary.
        crate::windows_mouse::with_physical_coordinates(|| {
            let mut point = POINT::default();
            if unsafe {
                GetAsyncKeyState(i32::from(VK_LBUTTON)) < 0 || GetCursorPos(&mut point) == 0
            } {
                return None;
            }
            Some(Drop {
                host: host_at(point),
                point: ScreenPoint {
                    x: point.x,
                    y: point.y,
                },
            })
        })
    }

    impl Tracker {
        pub(crate) fn observe_windows(
            &self,
            message: u32,
            point: POINT,
            wake: &crate::background::UiWake,
        ) {
            if matches!(message, WM_LBUTTONDOWN | WM_LBUTTONUP) {
                self.observe(
                    message == WM_LBUTTONDOWN,
                    Drop {
                        host: host_at(point),
                        point: ScreenPoint {
                            x: point.x,
                            y: point.y,
                        },
                    },
                    wake,
                );
            }
        }
    }

    pub(crate) fn launch_position(point: ScreenPoint) -> (i32, i32) {
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        };
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let raw = POINT {
            x: point.x,
            y: point.y,
        };
        let work = unsafe {
            let handle = MonitorFromPoint(raw, MONITOR_DEFAULTTONEAREST);
            (GetMonitorInfoW(handle, &mut monitor) != 0).then_some(monitor.rcWork)
        };
        work.map_or((point.x, point.y), |area| {
            (
                point.x.clamp(area.left, (area.right - 240).max(area.left)),
                point.y.clamp(area.top, (area.bottom - 160).max(area.top)),
            )
        })
    }

    /// The top-left corner for a window of `columns` cells next to `host`,
    /// whose grid is `host_columns` wide. A window that fills its monitor has
    /// no room beside it, and the terminal then picks the place itself.
    pub(crate) fn position_beside(
        host: Host,
        host_columns: u16,
        columns: u16,
    ) -> Option<(i32, i32)> {
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };
        crate::windows_mouse::with_physical_coordinates(|| {
            let mut area = RECT::default();
            let mut monitor = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: both calls only fill the local structures.
            unsafe {
                if GetWindowRect(host as _, &mut area) == 0
                    || GetMonitorInfoW(
                        MonitorFromWindow(host as _, MONITOR_DEFAULTTONEAREST),
                        &mut monitor,
                    ) == 0
                {
                    return None;
                }
            }
            let work = monitor.rcWork;
            super::beside(
                (area.left, area.top, area.right),
                (work.left, work.top, work.right),
                (host_columns, columns),
            )
        })
    }

    /// `wt.exe --size` came with Terminal 1.20. Older releases show an error
    /// dialog for it instead of opening a window.
    pub(crate) fn accepts_launch_size(host: Host) -> bool {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
            UI::WindowsAndMessaging::GetWindowThreadProcessId,
        };
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        // SAFETY: the handle is closed here, and the length bounds the buffer.
        let read = unsafe {
            let mut process = 0;
            GetWindowThreadProcessId(host as _, &mut process);
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
            if handle.is_null() {
                return false;
            }
            let read = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                path.as_mut_ptr(),
                &mut length,
            );
            CloseHandle(handle);
            read != 0
        };
        read && super::terminal_version(&String::from_utf16_lossy(&path[..length as usize]))
            .is_some_and(|version| version >= (1, 20))
    }

    pub(crate) fn valid_host(host: Host) -> bool {
        let mut area = RECT::default();
        // SAFETY: a stale HWND is rejected by the OS without dereferencing it.
        unsafe { GetWindowRect(host as _, &mut area) != 0 && IsWindowVisible(host as _) != 0 }
    }

    pub(crate) fn focus(host: Host) {
        // Best effort. Windows owns activation across foreground processes.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(host as _);
        }
    }
}

#[cfg(windows)]
pub(crate) use windows::{
    accepts_launch_size, focus, foreground_host, launch_position, position_beside,
    released_pointer, valid_host,
};

/// Windows are placed by their left, top and right edges.
#[cfg(any(windows, test))]
fn beside(
    window: (i32, i32, i32),
    work: (i32, i32, i32),
    (window_columns, columns): (u16, u16),
) -> Option<(i32, i32)> {
    let (left, top, right) = window;
    let width = (right - left) * i32::from(columns) / i32::from(window_columns.max(1));
    let top = top.max(work.1);
    if right + width <= work.2 {
        Some((right, top))
    } else if left - width >= work.0 {
        Some((left - width, top))
    } else {
        None
    }
}

/// The release of the packaged Terminal that `wt.exe` starts.
#[cfg(any(windows, test))]
fn terminal_version(path: &str) -> Option<(u32, u32)> {
    let version = path.split_once("\\Microsoft.WindowsTerminal_")?.1;
    let mut parts = version.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

#[cfg(not(windows))]
pub(super) fn launch_position(point: ScreenPoint) -> (i32, i32) {
    (point.x, point.y)
}

#[cfg(not(windows))]
pub(super) fn position_beside(_host: Host, _columns: u16, _new: u16) -> Option<(i32, i32)> {
    None
}

#[cfg(not(windows))]
pub(super) fn accepts_launch_size(_host: Host) -> bool {
    false
}

#[cfg(target_os = "linux")]
#[path = "tab_window_x11.rs"]
mod x11;

#[cfg(target_os = "linux")]
pub(super) use x11::{foreground_host, released_pointer, start_tracker, valid_host};

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn foreground_host() -> Option<Host> {
    None
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn valid_host(_host: Host) -> bool {
    false
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn released_pointer() -> Option<Drop> {
    None
}

#[cfg(not(windows))]
pub(super) fn focus(_host: Host) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(host: Option<Host>, x: i32) -> Drop {
        Drop {
            host,
            point: ScreenPoint { x, y: 150 },
        }
    }

    #[test]
    fn tracks_a_cross_window_drop_even_when_up_precedes_terminal_input() {
        let wake = crate::background::UiWake::default();
        let tracker = Tracker::default();
        tracker.observe(true, sample(Some(10), 100), &wake);
        tracker.observe(false, sample(Some(20), 500), &wake);
        let press = tracker.arm().unwrap();
        assert_eq!(press.host, 10);
        assert!(matches!(
            tracker.release(press),
            Release::Dropped(Drop { host: Some(20), .. })
        ));
        assert!(matches!(tracker.release(press), Release::Cancelled));
    }

    #[test]
    fn a_new_window_goes_beside_the_old_one_only_when_it_fits() {
        let work = (0, 0, 1920);
        assert_eq!(beside((0, 40, 1200), work, (120, 48)), Some((1200, 40)));
        assert_eq!(beside((700, -8, 1900), work, (120, 48)), Some((220, 0)));
        assert_eq!(beside((-8, -8, 1928), work, (190, 48)), None);
    }

    #[test]
    fn reads_the_terminal_release_from_its_package_folder() {
        let path = |package: &str| format!("C:\\Program Files\\WindowsApps\\{package}\\x.exe");
        assert_eq!(
            terminal_version(&path("Microsoft.WindowsTerminal_1.25.3131.0_x64__8wekyb")),
            Some((1, 25))
        );
        assert_eq!(
            terminal_version(&path("Microsoft.WindowsTerminalPreview_1.26.1.0")),
            None
        );
        assert_eq!(terminal_version("C:\\Windows\\System32\\conhost.exe"), None);
    }

    #[test]
    fn same_window_and_sub_threshold_releases_keep_local_drag_handling() {
        let wake = crate::background::UiWake::default();
        let tracker = Tracker::default();
        for end in [sample(Some(10), 500), sample(None, 102)] {
            tracker.observe(true, sample(Some(10), 100), &wake);
            let press = tracker.arm().unwrap();
            assert!(matches!(tracker.release(press), Release::Waiting));
            tracker.observe(false, end, &wake);
            assert!(matches!(tracker.release(press), Release::Cancelled));
        }
    }
}
