//! The local helper owns the native event loop. Neither helper uses the
//! terminal's input stream, escape sequences or clipboard protocol.
use super::{
    wire::{self, Input, Update, Window},
    *,
};
use std::{
    collections::{BTreeMap, VecDeque},
    num::NonZeroU32,
    sync::Arc,
    time::Instant,
};
use winit::{
    application::ApplicationHandler,
    dpi::{PhysicalPosition, PhysicalSize},
    event::{MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
    platform::{
        modifier_supplement::KeyEventExtModifierSupplement, scancode::PhysicalKeyExtScancode,
    },
    window::{CustomCursor, Icon, Window as Native, WindowId},
};

mod controls;
mod menu;
mod screen;
mod zoom;

// A small VT monogram for applications without an X11 icon. Draw it once
// per viewer so no desktop icon theme or image decoder is required.
fn vtcode_icon() -> Option<Icon> {
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0i32..64 {
        for x in 0i32..64 {
            let dx = x - x.clamp(12, 51);
            let dy = y - y.clamp(12, 51);
            let pixel = if dx * dx + dy * dy > 144 {
                [0, 0, 0, 0]
            } else if (16..48).contains(&y) && (3 * (x - 18).abs() - (48 - y)).abs() <= 10 {
                [78, 228, 245, 255]
            } else if ((33..58).contains(&x) && (16..23).contains(&y))
                || ((42..49).contains(&x) && (23..48).contains(&y))
            {
                [255, 255, 255, 255]
            } else {
                [22, 45, 93 + (63 - y) as u8, 255]
            };
            rgba.extend_from_slice(&pixel);
        }
    }
    Icon::from_rgba(rgba, 64, 64).ok()
}

struct Local {
    window: Arc<Native>,
    screen: screen::Screen,
    info: Window,
    icon: Option<Icon>,
    // What the server has sent so far, and where it differs from `pixels`.
    incoming: Vec<u32>,
    arrived: Vec<softbuffer::Rect>,
    // The server is in the middle of a repaint.
    held: bool,
    // The last complete picture, its size and what was not drawn yet.
    pixels: Vec<u32>,
    size: (u16, u16),
    dirty: Vec<softbuffer::Rect>,
    shown: bool,
    // Minimized or covered, as last reported to the server.
    hidden: bool,
    pointer: (u16, u16),
    resize: Resize,
    chrome: controls::Chrome,
    // The last presented frame included the menu.
    covered: bool,
    // Local pixels per remote pixel. Dialogs and popups follow their owner.
    zoom: f32,
    scaler: Option<zoom::Scaler>,
    // Remote and local sizes of the last full frame.
    drawn: Option<(usize, usize, usize, usize)>,
}

#[derive(Default)]
struct Resize {
    pending: Option<(u16, u16)>,
}

impl Resize {
    fn request(&mut self, current: (u16, u16), next: (u16, u16)) -> bool {
        // A resize back to the original dimensions must still supersede
        // an earlier request in flight over SSH.
        if next.0 == 0 || next.1 == 0 || next == self.pending.unwrap_or(current) {
            return false;
        }
        self.pending = Some(next);
        true
    }

    fn follow_remote(&mut self, next: (u16, u16)) -> bool {
        match self.pending {
            None => true,
            Some(size) => {
                if size == next {
                    self.pending = None;
                }
                false
            }
        }
    }
}
// Keep distant patches separate when a single bounding box would repaint
// thousands of unchanged pixels. Bound the number of native blits per frame.
fn record_damage(dirty: &mut Vec<softbuffer::Rect>, a: softbuffer::Rect) {
    const MAX_RECTS: usize = 8;
    let (mut x, mut y) = (a.x, a.y);
    let (mut w, mut h) = (a.width.get(), a.height.get());
    let full = dirty.len() == MAX_RECTS;
    dirty.retain(|prev| {
        let (pw, ph) = (prev.width.get(), prev.height.get());
        let (left, top) = (prev.x.min(x), prev.y.min(y));
        let width = (prev.x + pw).max(x + w) - left;
        let height = (prev.y + ph).max(y + h) - top;
        if !full && width * height > pw * ph + w * h + 1024 {
            return true;
        }
        (x, y, w, h) = (left, top, width, height);
        false
    });
    dirty.push(softbuffer::Rect {
        x,
        y,
        width: NonZeroU32::new(w).unwrap(),
        height: NonZeroU32::new(h).unwrap(),
    });
}

impl Local {
    // Show what has arrived.
    fn complete(&mut self) {
        let size = (self.info.w, self.info.h);
        let arrived = std::mem::take(&mut self.arrived);
        if self.size != size {
            self.size = size;
            self.pixels.clone_from(&self.incoming);
            self.drawn = None;
            self.dirty.clear();
            return;
        }
        for a in arrived {
            let left = a.y as usize * usize::from(size.0) + a.x as usize;
            for row in 0..a.height.get() as usize {
                let i = left + row * usize::from(size.0);
                let row = i..i + a.width.get() as usize;
                self.pixels[row.clone()].copy_from_slice(&self.incoming[row]);
            }
            record_damage(&mut self.dirty, a);
        }
    }

    fn draw(&mut self, menu: Option<&menu::View>) -> io::Result<()> {
        let size = self.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return Ok(());
        };
        let mut frame = self.screen.frame(width, height)?;
        let (sw, sh) = (usize::from(self.size.0), usize::from(self.size.1));
        let dw = size.width as usize;
        let dh = size.height as usize;
        let geometry = Some((sw, sh, dw, dh));
        // Whole number scales stay sharp. A window that has not caught up
        // with a resize yet is stretched to fit until it does.
        let smooth = self.zoom.fract() != 0.;
        let scaler = if (sw, sh) == (dw, dh) {
            None
        } else {
            let fits = |s: &zoom::Scaler| s.fits((sw, sh), (dw, dh), smooth);
            if !self.scaler.as_ref().is_some_and(fits) {
                self.scaler = Some(zoom::Scaler::new((sw, sh), (dw, dh), smooth));
            }
            self.scaler.as_ref()
        };
        // Only a buffer containing the last presentation, at the same
        // sizes, can accept a partial repaint. Exposure, resizes and new
        // buffers use a full copy. So does the menu, which blends with the
        // pixels below it.
        let covered = std::mem::replace(&mut self.covered, menu.is_some());
        if frame.retained()
            && !self.dirty.is_empty()
            && !covered
            && menu.is_none()
            && self.drawn == geometry
        {
            let mut damage = Vec::with_capacity(self.dirty.len());
            for a in &self.dirty {
                let (x, y) = (a.x as usize, a.y as usize);
                let (w, h) = (a.width.get() as usize, a.height.get() as usize);
                let Some(scaler) = scaler else {
                    for row in y..y + h {
                        let i = row * sw + x;
                        frame[i..i + w].copy_from_slice(&self.pixels[i..i + w]);
                    }
                    damage.push(*a);
                    continue;
                };
                let (cols, rows) = scaler.reach(x..x + w, y..y + h);
                let (Some(width), Some(height)) = (
                    NonZeroU32::new(cols.len() as u32),
                    NonZeroU32::new(rows.len() as u32),
                ) else {
                    continue;
                };
                scaler.fill(&mut frame, &self.pixels, cols.clone(), rows.clone());
                damage.push(softbuffer::Rect {
                    x: cols.start as u32,
                    y: rows.start as u32,
                    width,
                    height,
                });
            }
            self.dirty.clear();
            if !damage.is_empty() {
                self.window.pre_present_notify();
                frame.present(Some(&damage))?;
            }
            return Ok(());
        }
        match scaler {
            None => frame.copy_from_slice(&self.pixels),
            Some(scaler) => scaler.fill(&mut frame, &self.pixels, 0..dw, 0..dh),
        }
        self.drawn = geometry;
        if let Some(view) = menu {
            let scale = self.window.scale_factor() as f32;
            menu::paint(&mut frame, size.into(), scale, view);
        }
        self.window.pre_present_notify();
        frame.present(None)?;
        self.dirty.clear();
        Ok(())
    }
    fn remote_point(&self, x: f64, y: f64) -> (u16, u16) {
        let size = self.window.inner_size();
        (
            (x * f64::from(self.info.w) / f64::from(size.width.max(1))) as u16,
            (y * f64::from(self.info.h) / f64::from(size.height.max(1))) as u16,
        )
    }
}

fn keycode(key: PhysicalKey) -> Option<u8> {
    use KeyCode::*;
    // Xvfb uses evdev codes + 8. The extended Windows set-1 codes for the
    // navigation cluster and right modifiers differ from Linux.
    let scan = match key {
        PhysicalKey::Code(k) => match k {
            NumpadEnter => 96,
            ControlRight => 97,
            NumpadDivide => 98,
            PrintScreen => 99,
            AltRight => 100,
            Home => 102,
            ArrowUp => 103,
            PageUp => 104,
            ArrowLeft => 105,
            ArrowRight => 106,
            End => 107,
            ArrowDown => 108,
            PageDown => 109,
            Insert => 110,
            Delete => 111,
            Pause => 119,
            SuperLeft => 125,
            SuperRight => 126,
            ContextMenu => 127,
            _ => k.to_scancode()?,
        },
        _ => return None,
    };
    (1..=247).contains(&scan).then(|| (scan + 8) as u8)
}

fn title(info: &Window) -> String {
    format!("{} — VTCode Remote", info.title)
}

fn monitor_bounds(
    monitor: &winit::monitor::MonitorHandle,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
        use winit::platform::windows::MonitorHandleExtWindows;
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: the OS validates the monitor handle and fills our MONITORINFO.
        if unsafe { GetMonitorInfoW(monitor.hmonitor() as _, &mut info) } != 0 {
            let r = info.rcWork;
            return (
                PhysicalPosition::new(r.left, r.top),
                PhysicalSize::new((r.right - r.left) as u32, (r.bottom - r.top) as u32),
            );
        }
    }
    (monitor.position(), monitor.size())
}

// Windows zooms and fades top-level windows in and out. Native menus and
// tooltips don't, and remote ones should appear just as fast.
fn instant_popup(window: &Native) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Dwm::{
            DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
        };
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(raw) = handle.as_raw()
        {
            let disable: i32 = 1;
            // SAFETY: a live window handle and a BOOL-sized value.
            unsafe {
                DwmSetWindowAttribute(
                    raw.hwnd.get() as _,
                    DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                    (&raw const disable).cast(),
                    size_of::<i32>() as u32,
                );
            }
        }
    }
    #[cfg(not(windows))]
    let _ = window;
}

fn dialog_axis(origin: i32, parent: u32, child: u32, start: i32, span: u32) -> i32 {
    let centered = origin + (parent as i32 - child as i32) / 2;
    centered.clamp(start, start + span.saturating_sub(child) as i32)
}

// Transient dialogs often map at (0, 0) in X11, expecting the window
// manager to place them. Use the actual frame sizes on the owner's monitor
// once, before showing the window. Later moves belong to the user.
fn place_dialog(parent: &Native, dialog: &Native) {
    let (Ok(origin), Some(monitor)) = (parent.outer_position(), parent.current_monitor()) else {
        return;
    };
    let (start, span) = monitor_bounds(&monitor);
    let owner = parent.outer_size();
    let frame = dialog.outer_size();
    let inner = dialog.inner_size();
    let fit = PhysicalSize::new(
        inner
            .width
            .saturating_sub(frame.width.saturating_sub(span.width))
            .max(1),
        inner
            .height
            .saturating_sub(frame.height.saturating_sub(span.height))
            .max(1),
    );
    if fit != inner {
        let _ = dialog.request_inner_size(fit);
    }
    dialog.set_outer_position(PhysicalPosition::new(
        dialog_axis(origin.x, owner.width, frame.width, start.x, span.width),
        dialog_axis(origin.y, owner.height, frame.height, start.y, span.height),
    ));
}

struct Packet {
    update: Update,
    body: Vec<u8>,
    // Rows for the patches in the body that need decoding, in order.
    decoded: VecDeque<Vec<u8>>,
    // Bytes received for this packet.
    size: usize,
}

// A short row copy or preview can cover many pixels. Limit the work per
// packet as well as the decompressed byte count.
const MAX_WORK: usize = wire::MAX_PIXELS * 3;

fn limit_work(remaining: &mut usize, a: wire::Area) -> io::Result<()> {
    *remaining = remaining
        .checked_sub(a.bytes() / 4)
        .ok_or_else(|| io::Error::other("Excessive display work"))?;
    Ok(())
}

// Runs on the reader thread, so that photos and video don't hold up input
// or other windows.
fn decode(mut batch: &[u8]) -> io::Result<VecDeque<Vec<u8>>> {
    let mut decoded = VecDeque::new();
    let mut remaining = MAX_WORK;
    while !batch.is_empty() {
        let (_, a, patch) = wire::take(&mut batch)?;
        limit_work(&mut remaining, a)?;
        if let Some(rows) = patch.expand(a) {
            decoded.push_back(rows?);
        }
    }
    Ok(decoded)
}

// Hold back the receipt for frames smaller than this. Sending it along with
// the next input saves a packet per keystroke. Larger frames measure the
// connection, and the server may be waiting to send more.
const SMALL_FRAME: usize = 4096;

const COPY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct ClipboardActions {
    modifiers: Option<(u32, ModifiersState)>,
    sequence: u64,
    pending: Option<(u64, u32, Instant)>,
}

impl ClipboardActions {
    // Only called for real key presses in a focused native window. A remote
    // packet can never trigger a read of the desktop clipboard.
    fn press(
        &mut self,
        id: u32,
        code: u8,
        key: Key<&str>,
        ch: Option<char>,
        repeat: bool,
        read: impl FnOnce() -> Option<String>,
    ) -> Option<Input> {
        let ctrl = ModifiersState::CONTROL;
        let shift = ModifiersState::SHIFT;
        let mods = self
            .modifiers
            .filter(|(window, _)| *window == id)
            .map_or(ModifiersState::empty(), |(_, mods)| mods);
        // Respect the local keyboard layout. AltGr and system shortcuts
        // must never be treated as a paste gesture.
        let letter_shortcut = mods == ctrl || mods == (ctrl | shift);
        let copy = match key {
            Key::Character("c" | "C") if letter_shortcut => true,
            Key::Character("v" | "V") if letter_shortcut => false,
            Key::Named(NamedKey::Insert) if mods == ctrl => true,
            Key::Named(NamedKey::Insert) if mods == shift => false,
            _ => return Some(Input::Key(id, code, true, ch)),
        };
        if repeat {
            return None;
        }
        if copy {
            self.sequence = self.sequence.wrapping_add(1);
            self.pending = Some((self.sequence, id, Instant::now()));
            Some(Input::Copy(id, code, self.sequence))
        } else if self
            .pending
            .is_some_and(|(_, window, sent)| window == id && sent.elapsed() < COPY_TIMEOUT)
        {
            // A fast remote copy/paste can beat the reply. Let the app
            // paste its own selection without uploading older local text.
            Some(Input::Key(id, code, true, ch))
        } else {
            self.pending = None;
            // Never fall back to pasting stale remote text on a failed read.
            let text = read().filter(|s| !s.is_empty() && s.len() <= wire::MAX_CLIP)?;
            Some(Input::Paste(id, code, text))
        }
    }

    fn blur(&mut self, window: u32) {
        self.modifiers.take_if(|(id, _)| *id == window);
        self.pending.take_if(|(_, id, _)| *id == window);
    }

    fn accept(&mut self, request: u64, text: &str) -> bool {
        self.pending
            .take_if(|(id, _, _)| *id == request)
            .is_some_and(|(_, _, sent)| sent.elapsed() < COPY_TIMEOUT)
            && !text.is_empty()
            && text.len() <= wire::MAX_CLIP
    }
}

struct Viewer {
    windows: BTreeMap<u32, Local>,
    graphics: screen::Graphics,
    fallback_icon: Option<Icon>,
    window_icons: bool,
    compact_pointer: bool,
    cursors: Vec<CustomCursor>,
    packets: mpsc::Receiver<Packet>,
    input: mpsc::SyncSender<Vec<Input>>,
    pending: Vec<Input>,
    frame_bytes: usize,
    deferred_ack: Option<u64>,
    window_actions: bool,
    adaptive: bool,
    clipboard: Option<arboard::Clipboard>,
    // None if this connection did not enable clipboard shortcuts.
    share_clipboard: Option<bool>,
    actions: ClipboardActions,
    controls: controls::Controls,
    ready: bool,
}
impl Viewer {
    fn set_cursor(&mut self, cursor: CustomCursor) {
        let local = self.controls.local_cursor.map(|(id, _)| id);
        for (id, w) in &self.windows {
            if local != Some(*id) {
                w.window.set_cursor(cursor.clone());
            }
        }
        self.controls.cursor = Some(cursor);
    }

    fn update_icon(&mut self, id: u32, icon: Option<Icon>) {
        let Some(w) = self.windows.get_mut(&id) else {
            return;
        };
        w.icon = icon;
        // A dialog can arrive before its parent's icon. Refresh inherited
        // icons too, while leaving any explicit dialog icon alone.
        for (&key, w) in &self.windows {
            if key != id && (w.info.parent != Some(id) || w.icon.is_some()) {
                continue;
            }
            let icon = w
                .icon
                .as_ref()
                .or_else(|| {
                    w.info
                        .parent
                        .and_then(|p| self.windows.get(&p)?.icon.as_ref())
                })
                .or(self.fallback_icon.as_ref())
                .cloned();
            w.window.set_window_icon(icon.clone());
            #[cfg(windows)]
            {
                use winit::platform::windows::WindowExtWindows;
                w.window.set_taskbar_icon(icon);
            }
        }
    }

    // Keep events from the same native dispatch together, especially
    // wheel press/release pairs. Flush before the event loop sleeps, so
    // isolated keystrokes need no coalescing timer.
    fn send(&mut self, event: Input) {
        if let Input::Point(id, ..) = event
            && let Some(last @ Input::Point(..)) = self.pending.last_mut()
            && matches!(last, Input::Point(prev, ..) if *prev == id)
        {
            *last = event;
            return;
        }
        self.pending.push(event);
        if self.pending.len() >= 32 {
            self.flush_input();
        }
    }
    fn flush_input(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let mut batch = std::mem::take(&mut self.pending);
        if let Some(seq) = self.deferred_ack.take() {
            batch.insert(0, Input::Receipt(seq));
        }
        // Drop redundant motion under backpressure. Never drop releases.
        if batch.iter().all(|e| matches!(e, Input::Point(..))) {
            let _ = self.input.try_send(batch);
        } else {
            let _ = self.input.send(batch);
        }
    }
    // Tell the server to pause a window nobody can see. Returns true for
    // the event of a window being minimized, whose size means nothing.
    fn update_visibility(&mut self, id: u32, event: &WindowEvent) -> bool {
        let Some(w) = self.windows.get_mut(&id) else {
            return false;
        };
        let (hidden, minimized) = match event {
            // Without a title bar the size is small, but not empty.
            WindowEvent::Resized(size) => {
                let minimized =
                    size.width == 0 || size.height == 0 || w.window.is_minimized().unwrap_or(false);
                (minimized, minimized)
            }
            WindowEvent::Occluded(hidden) => (*hidden, false),
            _ => return false,
        };
        if w.hidden != hidden {
            w.hidden = hidden;
            if self.adaptive {
                self.send(Input::Visible(id, !hidden));
            }
        }
        minimized
    }

    // Popups keep their remote offset from the owner, at the owner's scale.
    fn popup_position(&self, info: &Window) -> Option<PhysicalPosition<i32>> {
        let p = self.windows.get(&info.parent?)?;
        let orig = p.window.inner_position().ok()?;
        let offset =
            |a: i16, b: i16| ((i32::from(a) - i32::from(b)) as f32 * p.zoom).round() as i32;
        Some(PhysicalPosition::new(
            orig.x + offset(info.x, p.info.x),
            orig.y + offset(info.y, p.info.y),
        ))
    }

    fn show(&mut self, el: &ActiveEventLoop, info: Window) -> io::Result<()> {
        if !wire::dimensions(info.w, info.h) {
            return Err(io::Error::other("Invalid display dimensions"));
        }
        let count = usize::from(info.w) * usize::from(info.h);
        let others = self
            .windows
            .iter()
            .filter(|(id, _)| **id != info.id)
            .map(|(_, w)| w.incoming.len())
            .sum::<usize>();
        if others + count > wire::MAX_PIXELS * 3 {
            return Err(io::Error::other("Remote windows exceed memory limit"));
        }
        // X11 gives us pixels, including any scaling done by the toolkit.
        // Applying the monitor's scale here would enlarge an already
        // rasterized image and put popups in a different coordinate space.
        // Only the output scale the user picked is applied.
        let parent = info.parent.and_then(|id| self.windows.get(&id));
        let position = if info.popup {
            self.popup_position(&info)
        } else {
            parent.and_then(|p| p.window.outer_position().ok())
        };
        if let Some(w) = self.windows.get_mut(&info.id) {
            let follow = w.resize.follow_remote((info.w, info.h));
            if (info.w, info.h) != (w.info.w, w.info.h) {
                if follow {
                    let size = zoom::local((info.w, info.h), w.zoom);
                    let _ = w
                        .window
                        .request_inner_size(PhysicalSize::new(size.0, size.1));
                }
                // Keep drawing the old size until the new one is here.
                w.incoming = vec![0; count];
                w.arrived.clear();
            }
            if info.popup
                && let Some(p) = position
            {
                w.window.set_outer_position(p);
            }
            if info.title != w.info.title {
                w.window.set_title(&title(&info));
            }
            w.info = info;
            return Ok(());
        }
        if self.windows.len() >= 128 {
            return Err(io::Error::other("Too many remote windows"));
        }
        let parent = info.parent.and_then(|id| self.windows.get(&id));
        let zoom = parent.map_or_else(|| self.app_zoom(&info), |p| p.zoom);
        let size = zoom::local((info.w, info.h), zoom);
        let size = PhysicalSize::new(size.0, size.1);
        let icon = parent
            .and_then(|p| p.icon.as_ref())
            .or(self.fallback_icon.as_ref())
            .cloned();
        let mut attrs = Native::default_attributes()
            .with_window_icon(icon.clone())
            .with_title(title(&info))
            .with_inner_size(size)
            .with_visible(false)
            .with_active(!info.popup)
            .with_resizable(!info.popup)
            .with_decorations(!info.popup);
        if let Some(p) = position {
            attrs = attrs.with_position(p);
        }
        #[cfg(windows)]
        {
            use winit::{
                platform::windows::WindowAttributesExtWindows,
                raw_window_handle::{HasWindowHandle, RawWindowHandle},
            };
            attrs = attrs.with_taskbar_icon(icon);
            if let Some(p) = parent
                && let Ok(handle) = p.window.window_handle()
                && let RawWindowHandle::Win32(raw) = handle.as_raw()
            {
                attrs = attrs
                    .with_owner_window(raw.hwnd.get())
                    .with_skip_taskbar(info.popup);
            }
        }
        #[cfg(target_os = "linux")]
        if info.popup {
            use winit::platform::x11::WindowAttributesExtX11;
            attrs = attrs.with_override_redirect(true);
        }
        let window = Arc::new(el.create_window(attrs).map_err(describe)?);
        if !info.popup
            && let Some(p) = parent
        {
            place_dialog(&p.window, &window);
        }
        if info.popup {
            instant_popup(&window);
        }
        let screen = screen::Screen::new(&window, &self.graphics)?;
        let hide_title_bar = self.hides_title_bar(&info);
        let id = info.id;
        let mut local = Local {
            window,
            screen,
            size: (info.w, info.h),
            info,
            icon: None,
            incoming: vec![0; count],
            arrived: Vec::new(),
            held: false,
            pixels: vec![0; count],
            dirty: Vec::new(),
            shown: false,
            hidden: false,
            pointer: (0, 0),
            resize: Resize::default(),
            chrome: controls::Chrome::new(hide_title_bar),
            covered: false,
            zoom,
            scaler: None,
            drawn: None,
        };
        if hide_title_bar {
            local.update_title_bar(self.share_clipboard.is_some());
            // Keep the size the app asked for without the frame.
            let _ = local.window.request_inner_size(size);
        }
        self.windows.insert(id, local);
        Ok(())
    }
    fn packet(&mut self, el: &ActiveEventLoop, packet: Packet) -> io::Result<()> {
        let Packet {
            update,
            body: bytes,
            mut decoded,
            size,
        } = packet;
        match update {
            Update::Show(info) => self.show(el, info)?,
            Update::Hide(id) => {
                self.actions.blur(id);
                self.windows.remove(&id);
                self.forget_controls(id);
            }
            Update::Action(id, action) => self.window_action(id, action),
            Update::Icon {
                id, width, height, ..
            } => {
                let icon = if bytes.is_empty() {
                    None
                } else {
                    Icon::from_rgba(bytes, width.into(), height.into()).ok()
                };
                self.update_icon(id, icon);
            }
            Update::Pixels => {
                self.frame_bytes = self.frame_bytes.saturating_add(size);
                let mut batch = bytes.as_slice();
                let mut remaining = MAX_WORK;
                while !batch.is_empty() {
                    let (id, a, patch) = wire::take(&mut batch)?;
                    limit_work(&mut remaining, a)?;
                    let rows;
                    let patch = match patch {
                        wire::Patch::Predicted(_) | wire::Patch::Jpeg(_) => {
                            rows = decoded
                                .pop_front()
                                .ok_or_else(|| io::Error::other("Missing decoded pixels"))?;
                            wire::Patch::Rgb(&rows)
                        }
                        patch => patch,
                    };
                    if let Some(w) = self.windows.get_mut(&id) {
                        if patch == wire::Patch::Hold {
                            w.held = true;
                            continue;
                        }
                        patch.apply(a, w.info.w, w.info.h, &mut w.incoming)?;
                        let size = |v: u16| NonZeroU32::new(v.into());
                        if let (Some(width), Some(height)) = (size(a.w), size(a.h)) {
                            let (x, y) = (a.x.into(), a.y.into());
                            let a = softbuffer::Rect {
                                x,
                                y,
                                width,
                                height,
                            };
                            record_damage(&mut w.arrived, a);
                        }
                    }
                }
            }
            Update::Present(seq) => {
                let mut opened = None;
                let mut raise = None;
                for w in self.windows.values_mut() {
                    if std::mem::take(&mut w.held) || w.arrived.is_empty() {
                        continue;
                    }
                    w.complete();
                    if !w.shown {
                        w.window.set_visible(true);
                        w.shown = true;
                        opened = Some(w.info.id);
                        if !w.info.popup {
                            raise = Some(w.window.clone());
                        }
                    }
                    w.window.request_redraw();
                }
                // Apps usually start from the editor's terminal, so the
                // viewer is not the foreground process and Windows would
                // leave a new window behind the terminal. Take the
                // foreground for windows the user has not seen yet.
                if let Some(window) = raise {
                    window.focus_window();
                }
                if let Some(id) = opened {
                    self.remind_menu(id);
                }
                // Attach a small frame's receipt to the next input. With
                // continuous output, acknowledge at least every second
                // frame to leave space in the server's window.
                if self.deferred_ack.is_none() && self.frame_bytes < SMALL_FRAME {
                    self.deferred_ack = Some(seq);
                } else {
                    self.deferred_ack = None;
                    self.send(Input::Ack(seq));
                }
                self.frame_bytes = 0;
            }
            Update::Copied(request, text) => {
                if self.share_clipboard == Some(true)
                    && let Some(cb) = &mut self.clipboard
                    && self.actions.accept(request, &text)
                {
                    let _ = cb.set_text(text);
                }
            }
            Update::CursorRef(index) => {
                let cursor = self
                    .cursors
                    .get(usize::from(index))
                    .cloned()
                    .ok_or_else(|| io::Error::other("Unknown cursor reference"))?;
                self.set_cursor(cursor);
            }
            Update::Cursor(wire::Cursor {
                width,
                height,
                x,
                y,
                argb,
            }) => {
                if width > 128
                    || height > 128
                    || x >= width
                    || y >= height
                    || argb.len() != usize::from(width) * usize::from(height)
                {
                    return Err(io::Error::other("Invalid cursor dimensions"));
                }
                let pixels: Vec<u8> = argb
                    .into_iter()
                    .flat_map(|p| {
                        let [a, r, g, b] = p.to_be_bytes();
                        [r, g, b, a]
                    })
                    .collect();
                let source =
                    CustomCursor::from_rgba(pixels, width, height, x, y).map_err(describe)?;
                let cursor = el.create_custom_cursor(source);
                self.set_cursor(cursor.clone());
                if self.compact_pointer {
                    wire::remember_cursor(&mut self.cursors, cursor);
                }
            }
            // Handled by the decoder.
            Update::CursorImage { .. } | Update::Restart => {}
        }
        Ok(())
    }
}
impl ApplicationHandler<()> for Viewer {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if !self.ready {
            self.ready = true;
            if self.adaptive {
                self.send(Input::Adaptive);
            }
            if self.window_icons {
                self.send(Input::WindowIcons);
            }
            if self.compact_pointer {
                self.send(Input::CacheCursors);
            }
            if self.window_actions {
                self.send(Input::WindowActions);
            }
            // The private X screen has one font DPI. Let applications render
            // at that density before their first windows are created.
            let monitor = el
                .primary_monitor()
                .or_else(|| el.available_monitors().next());
            self.init_display_scale(monitor.map(|m| m.scale_factor()));
        }
    }
    fn user_event(&mut self, el: &ActiveEventLoop, _: ()) {
        loop {
            match self.packets.try_recv() {
                Ok(msg) => {
                    if self.packet(el, msg).is_err() {
                        el.exit();
                        break;
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    el.exit();
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let wake = self.tick_menu();
        el.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        self.flush_input();
    }
    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(id) = self
            .windows
            .values()
            .find(|w| w.window.id() == id)
            .map(|w| w.info.id)
        else {
            return;
        };
        if self.update_visibility(id, &event) || self.control(id, &event) {
            return;
        }
        let Some(w) = self.windows.get_mut(&id) else {
            return;
        };
        let (x, y) = w.pointer;
        let event = match event {
            WindowEvent::RedrawRequested => {
                if self.redraw(id).is_err() {
                    el.exit();
                }
                return;
            }
            WindowEvent::CloseRequested => Input::Close(id),
            WindowEvent::Focused(active) => {
                if !active {
                    self.actions.blur(id);
                }
                Input::Focus(id, active)
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.actions.modifiers = Some((id, modifiers.state()));
                return;
            }
            WindowEvent::Resized(size) if !w.info.popup => {
                let (width, height) = zoom::remote(size.into(), w.zoom);
                if !w.resize.request((w.info.w, w.info.h), (width, height)) {
                    return;
                }
                Input::Resize(id, width, height)
            }
            WindowEvent::Moved(pos) if !w.info.popup => Input::Move(id, pos.x, pos.y),
            WindowEvent::CursorMoved { position, .. } => {
                w.pointer = w.remote_point(position.x, position.y);
                Input::Point(id, w.pointer.0, w.pointer.1)
            }
            WindowEvent::MouseInput { button, state, .. } => {
                let button = match button {
                    MouseButton::Left => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Right => 3,
                    MouseButton::Back => 8,
                    MouseButton::Forward => 9,
                    _ => return,
                };
                Input::Button(id, x, y, button, state.is_pressed())
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(dx, dy) => (dx, dy),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32 / 50., p.y as f32 / 50.),
                };
                let (n, b) = if dy.abs() >= dx.abs() {
                    (dy.abs(), if dy > 0. { 4 } else { 5 })
                } else {
                    (dx.abs(), if dx > 0. { 7 } else { 6 })
                };
                Input::Wheel(id, x, y, b, (n.ceil() as u8).min(10))
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                let Some(code) = keycode(event.physical_key) else {
                    return;
                };
                let ch = event.text.as_ref().and_then(|s| s.chars().next());
                if event.state.is_pressed()
                    && w.window.has_focus()
                    && self.share_clipboard == Some(true)
                    && let Some(cb) = &mut self.clipboard
                {
                    let Some(input) = self.actions.press(
                        id,
                        code,
                        event.key_without_modifiers().as_ref(),
                        ch,
                        event.repeat,
                        || cb.get_text().ok(),
                    ) else {
                        return;
                    };
                    input
                } else {
                    Input::Key(id, code, event.state.is_pressed(), ch)
                }
            }
            _ => return,
        };
        self.send(event);
    }
}

struct Counted<R> {
    inner: R,
    bytes: usize,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes += n;
        Ok(n)
    }
}

fn read_packets(
    reader: impl Read,
    tx: &mpsc::SyncSender<Packet>,
    proxy: &winit::event_loop::EventLoopProxy<()>,
) -> io::Result<()> {
    let mut reader = Counted {
        inner: reader,
        bytes: 0,
    };
    let mut decoder = wire::Decoder::new()?;
    loop {
        let (update, body) = decoder.read_update(&mut reader)?;
        let decoded = if matches!(update, Update::Pixels) {
            decode(&body)?
        } else {
            VecDeque::new()
        };
        tx.send(Packet {
            update,
            body,
            decoded,
            size: std::mem::take(&mut reader.bytes),
        })
        .map_err(describe)?;
        proxy.send_event(()).map_err(describe)?;
    }
}
pub(super) fn run(clipboard: bool, pty: bool) -> io::Result<()> {
    let start = || -> io::Result<_> {
        let hello = wire::read::<wire::Hello>(&mut io::stdin().lock())?;
        let supported = hello.clone();
        hello.check_for_viewer(clipboard)?;
        let el = EventLoop::new().map_err(describe)?;
        let clipboard = if clipboard {
            Some(arboard::Clipboard::new().map_err(describe)?)
        } else {
            None
        };
        Ok((el, clipboard, supported))
    };
    let result = start();
    wire::send(
        &mut io::stdout(),
        &wire::Hello::new(result.as_ref().err().map(|e| e.to_string())),
    )?;
    io::stdout().flush()?;
    let (el, clipboard, supported) = result?;
    let compact_pointer = supported.compact_pointer;
    let settings = crate::portable::data_dir().join("remote-gui.json");
    let (tx, packets) = mpsc::sync_channel(32);
    let proxy = el.create_proxy();
    thread::spawn(move || {
        let _ = read_packets(io::stdin().lock(), &tx, &proxy);
        drop(tx);
        let _ = proxy.send_event(());
    });
    let (input, rx) = mpsc::sync_channel::<Vec<Input>>(32);
    thread::spawn(move || {
        let mut out = io::BufWriter::new(io::stdout().lock());
        for batch in rx {
            for msg in batch {
                let result = if (pty && matches!(msg, Input::Key(..)))
                    || ((!compact_pointer || pty) && matches!(msg, Input::Point(..)))
                {
                    wire::send(&mut out, &msg)
                } else {
                    wire::send_input(&mut out, &msg)
                };
                if result.is_err() {
                    return;
                }
            }
            if out.flush().is_err() {
                break;
            }
        }
    });
    let mut viewer = Viewer {
        windows: Default::default(),
        graphics: Default::default(),
        fallback_icon: vtcode_icon(),
        window_icons: supported.window_icons,
        compact_pointer,
        cursors: Vec::new(),
        window_actions: supported.window_actions,
        adaptive: supported.adaptive,
        share_clipboard: clipboard.is_some().then_some(true),
        clipboard,
        actions: Default::default(),
        controls: controls::Controls::new(settings),
        packets,
        input,
        pending: Vec::new(),
        frame_bytes: 0,
        deferred_ack: None,
        ready: false,
    };
    el.run_app(&mut viewer).map_err(describe)
}

#[test]
fn remote_gui_damage_keeps_distant_edits_separate_and_bounds_blits() {
    let mut dirty = Vec::new();
    let mark = |x, y| softbuffer::Rect {
        x,
        y,
        width: NonZeroU32::new(8).unwrap(),
        height: NonZeroU32::new(12).unwrap(),
    };
    record_damage(&mut dirty, mark(2, 4));
    record_damage(&mut dirty, mark(10, 4));
    record_damage(&mut dirty, mark(1500, 900));
    assert_eq!(dirty.len(), 2);
    assert_eq!(dirty[0].width.get(), 16);
    for i in 1..=16 {
        record_damage(&mut dirty, mark(50 * i, 50 * i));
        assert!(dirty.len() <= 8);
    }
    for a in [mark(2, 4), mark(10, 4), mark(1500, 900)]
        .into_iter()
        .chain((1..=16).map(|i| mark(50 * i, 50 * i)))
    {
        assert!(dirty.iter().any(|r| r.x <= a.x
            && r.y <= a.y
            && r.x + r.width.get() >= a.x + a.width.get()
            && r.y + r.height.get() >= a.y + a.height.get()));
    }
}

#[test]
fn remote_gui_only_explicit_paste_shortcuts_read_local_text() {
    let mut actions = ClipboardActions::default();
    let ctrl = ModifiersState::CONTROL;
    let shift = ModifiersState::SHIFT;
    let v = Key::Character("v");
    let insert = Key::Named(NamedKey::Insert);
    for (mods, key) in [
        (ModifiersState::empty(), v.clone()),
        (shift, v.clone()),
        (ctrl | ModifiersState::ALT, v.clone()),
        (ctrl | ModifiersState::SUPER, v.clone()),
        (ctrl | shift, insert.clone()),
        (ctrl, Key::Character("x")),
        (ctrl, Key::Character("k")),
    ] {
        actions.modifiers = Some((7, mods));
        assert!(matches!(
            actions.press(7, 55, key, None, false, || panic!(
                "unexpected clipboard read"
            )),
            Some(Input::Key(7, 55, true, None))
        ));
    }
    for (mods, key) in [
        (ctrl, v.clone()),
        (ctrl | shift, v.clone()),
        (shift, insert),
    ] {
        actions.modifiers = Some((7, mods));
        assert!(matches!(
            actions.press(7, 55, key.clone(), None, false, || Some("pasted 🦀".into())),
            Some(Input::Paste(7, 55, text)) if text == "pasted 🦀"
        ));
        assert!(
            actions
                .press(7, 55, key, None, true, || panic!("repeat"))
                .is_none()
        );
    }
    actions.modifiers = Some((7, ctrl));
    assert!(matches!(
        actions.press(8, 55, v.clone(), None, false, || panic!("wrong window")),
        Some(Input::Key(..))
    ));
    for text in [
        None,
        Some(String::new()),
        Some("x".repeat(wire::MAX_CLIP + 1)),
    ] {
        assert!(
            actions
                .press(7, 55, v.clone(), None, false, || text)
                .is_none()
        );
    }
}

#[test]
fn remote_gui_copy_requires_a_single_recent_reply_to_the_latest_gesture() {
    let mut actions = ClipboardActions::default();
    let ctrl = ModifiersState::CONTROL;
    let copy = |actions: &mut ClipboardActions, mods, key| {
        actions.modifiers = Some((7, mods));
        let Some(Input::Copy(7, _, request)) = actions.press(7, 54, key, None, false, || {
            panic!("copy read the local clipboard")
        }) else {
            panic!("missing copy request")
        };
        request
    };
    assert!(!actions.accept(1, "unsolicited"));
    let c = Key::Character("c");
    let old = copy(&mut actions, ctrl, c.clone());
    let new = copy(&mut actions, ctrl | ModifiersState::SHIFT, c.clone());
    assert!(!actions.accept(old, "old"));
    assert!(actions.accept(new, "new"));
    assert!(!actions.accept(new, "again"));
    let id = copy(&mut actions, ctrl, Key::Named(NamedKey::Insert));
    actions.blur(7);
    assert!(!actions.accept(id, "lost focus"));
    let id = copy(&mut actions, ctrl, c.clone());
    actions.pending.as_mut().unwrap().2 -= Duration::from_secs(6);
    assert!(!actions.accept(id, "late"));
    let id = copy(&mut actions, ctrl, c.clone());
    assert!(!actions.accept(id, &"x".repeat(wire::MAX_CLIP + 1)));
    assert!(!actions.accept(id, "second attempt"));
    let id = copy(&mut actions, ctrl, c);
    assert!(matches!(
        actions.press(7, 55, Key::Character("v"), None, false, || {
            panic!("paste raced the copy reply and exposed old text")
        }),
        Some(Input::Key(7, 55, true, None))
    ));
    assert!(actions.accept(id, "just copied"));
}

#[test]
fn remote_gui_dialog_placement_stays_on_the_owners_monitor() {
    assert_eq!(dialog_axis(150, 1440, 800, 0, 1920), 470);
    assert_eq!(dialog_axis(-200, 500, 800, 0, 1920), 0);
    assert_eq!(dialog_axis(1500, 800, 800, 0, 1920), 1120);
    assert_eq!(dialog_axis(-1540, 1200, 700, -1920, 1920), -1290);
    assert_eq!(dialog_axis(200, 700, 1200, 40, 1000), 40);
}

#[test]
fn remote_gui_resize_back_to_original_supersedes_an_in_flight_resize() {
    let original = (800, 600);
    let larger = (960, 720);
    let mut resize = Resize::default();
    assert!(!resize.request(original, (0, 0)));
    assert!(!resize.request(original, original));
    assert!(resize.request(original, larger));
    assert!(!resize.request(original, larger));
    assert!(resize.request(original, original));
    assert!(!resize.follow_remote(larger));
    assert!(!resize.follow_remote(original));
    assert!(resize.follow_remote(larger));
    // The X server can also coalesce intermediate sizes.
    assert!(resize.request(original, larger));
    assert!(resize.request(original, original));
    assert!(!resize.follow_remote(original));
    assert!(resize.follow_remote(larger));
}
