//! Local window controls: the menu at the top edge, moving and resizing
//! windows without a title bar, and requests made by an app's own title bar.
use super::{menu::*, *};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Theme, WindowLevel};
use wire::WindowAction;

const OPEN_DELAY: Duration = Duration::from_millis(200);
const CLOSE_DELAY: Duration = Duration::from_millis(350);
// How long to show where the menu is while there is no title bar.
const REMINDER: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
enum Stage {
    Near(Option<Instant>),
    Reminder(Instant),
    Open(Option<Instant>),
}

struct Menu {
    window: u32,
    stage: Stage,
    hover: Option<Item>,
    pressed: Option<Item>,
    // Digits typed into a scale field. Keys go to the menu.
    editing: Option<(Scale, String)>,
}

impl Menu {
    fn new(window: u32, stage: Stage) -> Self {
        Self {
            window,
            stage,
            hover: None,
            pressed: None,
            editing: None,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    // Title bars are hidden unless the user turned them on for an app.
    shown_title_bars: BTreeSet<String>,
    // Output scale in percent for apps not shown at 100%.
    zoom: BTreeMap<String, u16>,
    // Display scale in percent when it differs from the local monitor's.
    display_scale: Option<u16>,
}

impl Preferences {
    fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    // Dialogs always keep their frame.
    fn hides_title_bar(&self, info: &Window) -> bool {
        !info.popup
            && info.parent.is_none()
            && !info
                .app
                .as_ref()
                .is_some_and(|app| self.shown_title_bars.contains(app))
    }

    fn zoom(&self, info: &Window) -> f32 {
        info.app
            .as_ref()
            .and_then(|app| self.zoom.get(app))
            .map_or(1., |&percent| zoom::factor(percent))
    }

    fn save_title_bar(&mut self, path: &Path, app: &str, show: bool) -> io::Result<()> {
        self.save(path, |p| {
            if show {
                p.shown_title_bars.insert(app.into());
            } else {
                p.shown_title_bars.remove(app);
            }
        })
    }

    fn save_display_scale(&mut self, path: &Path, percent: Option<u16>) -> io::Result<()> {
        self.save(path, |p| p.display_scale = percent)
    }

    fn save_zoom(&mut self, path: &Path, app: &str, percent: u16) -> io::Result<()> {
        self.save(path, |p| {
            if percent == 100 {
                p.zoom.remove(app);
            } else {
                p.zoom.insert(app.into(), percent);
            }
        })
    }

    // Other connections have their own viewer. Change one app in the
    // current file instead of writing back an old copy.
    fn save(&mut self, path: &Path, change: impl FnOnce(&mut Self)) -> io::Result<()> {
        *self = Self::load(path);
        change(self);
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("No settings folder"))?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Controls {
    preferences: Preferences,
    path: std::path::PathBuf,
    menu: Option<Menu>,
    // Buttons held by the remote app, and those used up by local controls.
    held: BTreeSet<MouseButton>,
    local: BTreeSet<MouseButton>,
    // Keys typed into the menu. Their releases must not reach the app.
    typed: BTreeSet<PhysicalKey>,
    // The display scale in use, and the one that follows the local monitor.
    display: u16,
    auto_display: u16,
    pub cursor: Option<CustomCursor>,
    // This window shows a local pointer shape instead of the remote one.
    pub local_cursor: Option<(u32, CursorIcon)>,
}

impl Controls {
    pub(super) fn new(path: std::path::PathBuf) -> Self {
        Self {
            preferences: Preferences::load(&path),
            path,
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub(super) struct Chrome {
    position: (f32, f32),
    hide_title_bar: bool,
    undecorated: bool,
    on_top: bool,
    // Maximized and full screen, as last reported to the app.
    state: (bool, bool),
}

impl Chrome {
    pub(super) fn new(hide_title_bar: bool) -> Self {
        Self {
            hide_title_bar,
            ..Default::default()
        }
    }
}

// The native border is gone along with the title bar.
fn resize_edge(size: (u32, u32), scale: f32, (x, y): (f32, f32)) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    let (w, h) = (size.0 as f32, size.1 as f32);
    let (edge, corner) = (5. * scale, 14. * scale);
    if x < 0. || y < 0. || x >= w || y >= h {
        return None;
    }
    if x >= edge && y >= edge && x < w - edge && y < h - edge {
        return None;
    }
    let (left, right) = (x < corner, x >= w - corner);
    let (top, bottom) = (y < corner, y >= h - corner);
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => NorthWest,
        (_, true, true, _) => NorthEast,
        (true, _, _, true) => SouthWest,
        (_, true, _, true) => SouthEast,
        (true, ..) => West,
        (_, true, ..) => East,
        (_, _, true, _) => North,
        _ => South,
    })
}

impl Local {
    fn size(&self) -> (u32, u32) {
        self.window.inner_size().into()
    }

    fn scale(&self) -> f32 {
        self.window.scale_factor() as f32
    }

    // Dialogs keep their native frame and have no menu of their own.
    fn is_main(&self) -> bool {
        !self.info.popup && self.info.parent.is_none()
    }

    fn layout(&self, clipboard: bool) -> Option<Layout> {
        self.is_main()
            .then(|| Layout::new(self.size(), self.scale(), clipboard))
            .flatten()
    }

    // Without room for the menu there would be no way to bring the title
    // bar back, so small windows always keep it. Hiding it makes the client
    // area taller, which means this check cannot alternate.
    pub(super) fn update_title_bar(&mut self, clipboard: bool) {
        if self.size().0 == 0 || self.size().1 == 0 {
            return;
        }
        let hide = self.chrome.hide_title_bar && self.layout(clipboard).is_some();
        if hide == self.chrome.undecorated {
            return;
        }
        self.chrome.undecorated = hide;
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowExtWindows;
            self.window.set_undecorated_shadow(hide);
        }
        self.window.set_decorations(!hide);
    }

    fn edge(&self) -> Option<ResizeDirection> {
        if !self.chrome.undecorated
            || self.window.is_maximized()
            || self.window.fullscreen().is_some()
        {
            return None;
        }
        let (x, y) = self.chrome.position;
        // The middle of the top edge opens the menu.
        if zone(self.size().0, self.scale(), x, y) == Zone::Edge {
            return None;
        }
        resize_edge(self.size(), self.scale(), (x, y))
    }

    fn set_fullscreen(&self, on: bool) {
        self.window
            .set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
    }
}

impl Viewer {
    pub(super) fn redraw(&mut self, id: u32) -> io::Result<()> {
        let Some(w) = self.windows.get_mut(&id) else {
            return Ok(());
        };
        let view = self
            .controls
            .menu
            .as_ref()
            .filter(|m| m.window == id)
            .map(|m| View {
                title: w.info.title.clone(),
                title_bar: !w.chrome.hide_title_bar,
                on_top: w.chrome.on_top,
                fullscreen: w.window.fullscreen().is_some(),
                maximized: w.window.is_maximized(),
                clipboard: self.share_clipboard,
                dark: w.window.theme() != Some(Theme::Light),
                display: self.controls.display,
                zoom: zoom::percent(w.zoom),
                editing: m.editing.clone(),
                hover: m.hover,
                open: matches!(m.stage, Stage::Open(_)),
            });
        w.draw(view.as_ref())
    }

    // Leaving the menu in any way but Escape keeps what was typed.
    fn set_menu(&mut self, menu: Option<Menu>) {
        let typed = self
            .controls
            .menu
            .as_mut()
            .and_then(|m| Some((m.window, m.editing.take()?)));
        if let Some((id, (setting, text))) = typed {
            self.commit_scale(id, setting, &text);
        }
        for id in [&self.controls.menu, &menu]
            .into_iter()
            .flatten()
            .map(|m| m.window)
        {
            if let Some(w) = self.windows.get(&id) {
                w.window.request_redraw();
            }
        }
        self.controls.menu = menu;
    }

    fn open_layout(&self, id: u32) -> Option<Layout> {
        self.controls
            .menu
            .as_ref()
            .filter(|m| m.window == id && matches!(m.stage, Stage::Open(_)))?;
        self.windows
            .get(&id)?
            .layout(self.share_clipboard.is_some())
    }

    fn use_local_cursor(&mut self, id: u32, icon: Option<CursorIcon>) {
        let next = icon.map(|icon| (id, icon));
        if self.controls.local_cursor == next {
            return;
        }
        if let Some((old, _)) = self.controls.local_cursor.take()
            && let Some(w) = self.windows.get(&old)
        {
            match &self.controls.cursor {
                Some(cursor) => w.window.set_cursor(cursor.clone()),
                None => w.window.set_cursor(CursorIcon::Default),
            }
        }
        if let (Some(icon), Some(w)) = (icon, self.windows.get(&id)) {
            w.window.set_cursor(icon);
        }
        self.controls.local_cursor = next;
    }

    // Returns true if the pointer is on a local control.
    fn pointer(&mut self, id: u32) -> bool {
        let Some(w) = self.windows.get(&id) else {
            return false;
        };
        // Never interrupt a drag or selection in the remote app.
        if !self.controls.held.is_empty() {
            return false;
        }
        let (x, y) = w.chrome.position;
        let now = Instant::now();
        if let Some(layout) = self.open_layout(id) {
            let inside = layout.rect.contains(x, y);
            let hover = layout.hit(x, y);
            let Some(menu) = &mut self.controls.menu else {
                return false;
            };
            let Stage::Open(close) = &mut menu.stage else {
                return false;
            };
            // A field being typed into keeps the menu open.
            if inside || menu.editing.is_some() {
                *close = None;
            } else {
                close.get_or_insert(now + CLOSE_DELAY);
            }
            if menu.hover != hover {
                menu.hover = hover;
                w.window.request_redraw();
            }
            if inside {
                self.use_local_cursor(id, Some(CursorIcon::Default));
                return true;
            }
        } else {
            let zone = match w.layout(self.share_clipboard.is_some()) {
                Some(_) => zone(w.size().0, w.scale(), x, y),
                None => Zone::Away,
            };
            let current = self
                .controls
                .menu
                .as_ref()
                .filter(|m| m.window == id)
                .map(|m| m.stage);
            let next = match (zone, current) {
                (Zone::Edge, Some(Stage::Near(Some(at)))) => Some(Stage::Near(Some(at))),
                (Zone::Edge, _) => Some(Stage::Near(Some(now + OPEN_DELAY))),
                (Zone::Near, _) => Some(Stage::Near(None)),
                (Zone::Away, Some(Stage::Reminder(until))) => Some(Stage::Reminder(until)),
                (Zone::Away, _) => None,
            };
            if current.is_none() != next.is_none() {
                self.set_menu(next.map(|stage| Menu::new(id, stage)));
            } else if let (Some(stage), Some(menu)) = (next, &mut self.controls.menu) {
                menu.stage = stage;
            }
        }
        let icon = self
            .windows
            .get(&id)
            .and_then(Local::edge)
            .map(CursorIcon::from);
        self.use_local_cursor(id, icon);
        icon.is_some()
    }

    /// Handle an event locally. Returns false to pass it to the remote app.
    pub(super) fn control(&mut self, id: u32, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(w) = self.windows.get_mut(&id) {
                    w.chrome.position = (position.x as f32, position.y as f32);
                }
                self.pointer(id)
            }
            WindowEvent::CursorLeft { .. } => {
                match &mut self.controls.menu {
                    Some(m) if m.window == id => match &mut m.stage {
                        Stage::Open(_) if m.editing.is_some() => {}
                        Stage::Open(close) => {
                            close.get_or_insert(Instant::now() + CLOSE_DELAY);
                        }
                        Stage::Near(_) => self.set_menu(None),
                        Stage::Reminder(_) => {}
                    },
                    _ => {}
                }
                false
            }
            WindowEvent::MouseInput { button, state, .. } if state.is_pressed() => {
                let Some(w) = self.windows.get(&id) else {
                    return false;
                };
                let (x, y) = w.chrome.position;
                let left = *button == MouseButton::Left;
                if let Some(layout) = self.open_layout(id) {
                    if layout.rect.contains(x, y) {
                        self.controls.local.insert(*button);
                        let item = layout.hit(x, y).filter(|_| left);
                        if item == Some(Item::Drag) {
                            let _ = w.window.drag_window();
                        }
                        let mut typed = None;
                        if let Some(m) = &mut self.controls.menu {
                            m.pressed = item;
                            let editing = m.editing.as_ref().map(|(s, _)| *s);
                            match item {
                                Some(Item::Field(s)) if editing == Some(s) => {}
                                // A preset replaces whatever was typed.
                                Some(Item::Preset(s, _)) if editing == Some(s) => m.editing = None,
                                _ => typed = m.editing.take(),
                            }
                        }
                        if let Some((setting, text)) = typed {
                            self.commit_scale(id, setting, &text);
                        }
                        return true;
                    }
                    self.set_menu(None);
                }
                if left
                    && self.controls.held.is_empty()
                    && let Some(w) = self.windows.get(&id)
                    && let Some(edge) = w.edge()
                {
                    self.controls.local.insert(*button);
                    let _ = w.window.drag_resize_window(edge);
                    return true;
                }
                // A click near the edge belongs to the app. Don't open the
                // menu on top of whatever the click just did.
                if matches!(&self.controls.menu, Some(m) if matches!(m.stage, Stage::Near(_))) {
                    self.set_menu(None);
                }
                self.controls.held.insert(*button);
                false
            }
            WindowEvent::MouseInput { button, .. } => {
                if !self.controls.local.remove(button) {
                    self.controls.held.remove(button);
                    return false;
                }
                let position = self.windows.get(&id).map(|w| w.chrome.position);
                if let Some(layout) = self.open_layout(id)
                    && let Some((x, y)) = position
                    && let Some(m) = &mut self.controls.menu
                    && let Some(item) = m.pressed.take()
                    && layout.hit(x, y) == Some(item)
                {
                    self.choose(id, item);
                }
                true
            }
            WindowEvent::MouseWheel { .. } => self
                .open_layout(id)
                .zip(self.windows.get(&id))
                .is_some_and(|(layout, w)| {
                    let (x, y) = w.chrome.position;
                    layout.rect.contains(x, y)
                }),
            WindowEvent::KeyboardInput { event, .. } if !event.state.is_pressed() => {
                self.controls.typed.remove(&event.physical_key)
            }
            WindowEvent::KeyboardInput { event, .. }
                if self
                    .controls
                    .menu
                    .as_ref()
                    .is_some_and(|m| m.window == id && m.editing.is_some()) =>
            {
                self.controls.typed.insert(event.physical_key);
                self.edit_scale(id, event);
                true
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.logical_key == Key::Named(NamedKey::Escape)
                    && self.open_layout(id).is_some() =>
            {
                self.close_menu();
                true
            }
            WindowEvent::Focused(false) => {
                if matches!(&self.controls.menu, Some(m) if m.window == id) {
                    self.close_menu();
                }
                false
            }
            WindowEvent::Resized(_) => {
                let mut report = None;
                if let Some(w) = self.windows.get_mut(&id) {
                    w.update_title_bar(self.share_clipboard.is_some());
                    let state = (w.window.is_maximized(), w.window.fullscreen().is_some());
                    if w.chrome.state != state {
                        w.chrome.state = state;
                        report = Some(Input::State(id, state.0, state.1));
                    }
                }
                if self.window_actions
                    && let Some(report) = report
                {
                    self.send(report);
                }
                false
            }
            _ => false,
        }
    }

    fn close_menu(&mut self) {
        self.set_menu(None);
        if let Some((id, _)) = self.controls.local_cursor {
            self.use_local_cursor(id, None);
        }
    }

    fn choose(&mut self, id: u32, item: Item) {
        let Some(w) = self.windows.get_mut(&id) else {
            return;
        };
        match item {
            Item::Drag => return,
            Item::Field(setting) => {
                if let Some(m) = &mut self.controls.menu {
                    m.editing.get_or_insert_with(|| (setting, String::new()));
                }
                w.window.request_redraw();
                return;
            }
            Item::Preset(Scale::Output, percent) => {
                self.set_zoom(id, percent);
                return;
            }
            Item::Preset(Scale::Display, percent) => {
                w.window.request_redraw();
                self.set_display_scale(percent);
                return;
            }
            Item::OnTop => {
                w.chrome.on_top = !w.chrome.on_top;
                w.window.set_window_level(if w.chrome.on_top {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                });
                w.window.request_redraw();
                return;
            }
            Item::Clipboard => {
                w.window.request_redraw();
                self.share_clipboard = self.share_clipboard.map(|on| !on);
                // A reply to an earlier copy must not arrive after this.
                self.actions.pending = None;
                return;
            }
            Item::Minimize => w.window.set_minimized(true),
            Item::Maximize => {
                let on = !w.window.is_maximized();
                if w.window.fullscreen().is_some() {
                    w.set_fullscreen(false);
                }
                w.window.set_maximized(on);
            }
            Item::Close => self.send(Input::Close(id)),
            Item::Fullscreen => w.set_fullscreen(w.window.fullscreen().is_none()),
            Item::Screenshot => {
                let bytes: Vec<u8> = w
                    .pixels
                    .iter()
                    .flat_map(|p| {
                        let [_, r, g, b] = p.to_be_bytes();
                        [r, g, b, 255]
                    })
                    .collect();
                if self.clipboard.is_none() {
                    self.clipboard = arboard::Clipboard::new().ok();
                }
                if let Some(cb) = &mut self.clipboard {
                    let _ = cb.set_image(arboard::ImageData {
                        width: w.size.0.into(),
                        height: w.size.1.into(),
                        bytes: bytes.into(),
                    });
                }
            }
            Item::TitleBar => {
                let hide = !w.chrome.hide_title_bar;
                let app = w.info.app.clone();
                for (key, w) in &mut self.windows {
                    if *key == id || (app.is_some() && w.info.app == app && w.is_main()) {
                        w.chrome.hide_title_bar = hide;
                        w.update_title_bar(self.share_clipboard.is_some());
                    }
                }
                if let Some(app) = app {
                    // The choice still applies to this session if the
                    // settings folder is read-only.
                    let Controls {
                        preferences, path, ..
                    } = &mut self.controls;
                    let _ = preferences.save_title_bar(path, &app, !hide);
                }
                self.close_menu();
                self.remind_menu(id);
                return;
            }
        }
        self.close_menu();
    }

    pub(super) fn hides_title_bar(&self, info: &Window) -> bool {
        self.controls.preferences.hides_title_bar(info)
    }

    pub(super) fn app_zoom(&self, info: &Window) -> f32 {
        self.controls.preferences.zoom(info)
    }

    fn edit_scale(&mut self, id: u32, event: &winit::event::KeyEvent) {
        let Some(m) = &mut self.controls.menu else {
            return;
        };
        let Some((setting, text)) = &mut m.editing else {
            return;
        };
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => {
                let (setting, text) = (*setting, std::mem::take(text));
                m.editing = None;
                self.commit_scale(id, setting, &text);
            }
            Key::Named(NamedKey::Escape) => m.editing = None,
            Key::Named(NamedKey::Backspace) => {
                text.pop();
            }
            _ => {
                let digits = event.text.iter().flat_map(|t| t.chars());
                for ch in digits.filter(char::is_ascii_digit) {
                    if text.len() < 3 {
                        text.push(ch);
                    }
                }
            }
        }
        if let Some(w) = self.windows.get(&id) {
            w.window.request_redraw();
        }
    }

    // Nothing typed leaves the scale as it was.
    fn commit_scale(&mut self, id: u32, setting: Scale, text: &str) {
        let Ok(percent) = text.parse::<u16>() else {
            return;
        };
        match setting {
            Scale::Display => self.set_display_scale(percent),
            Scale::Output => self.set_zoom(id, percent),
        }
    }

    /// Start every connection at the saved display scale, or at the local
    /// monitor's. The remote display has one DPI for all its apps.
    pub(super) fn init_display_scale(&mut self, monitor: Option<f64>) {
        let auto = monitor.map(|scale| (scale * 100.).round() as u16);
        self.controls.auto_display = auto.unwrap_or(100);
        let saved = self.controls.preferences.display_scale;
        let Some(percent) = saved.or(auto) else {
            self.controls.display = 100;
            return;
        };
        self.controls.display = percent.clamp(zoom::MIN, zoom::MAX);
        self.send(Input::Dpi(zoom::dpi(self.controls.display)));
    }

    /// Apps that follow XSETTINGS redraw at the new size right away. Others
    /// pick it up when they start.
    fn set_display_scale(&mut self, percent: u16) {
        let percent = percent.clamp(zoom::MIN, zoom::MAX);
        if percent != self.controls.display {
            self.controls.display = percent;
            self.send(Input::Dpi(zoom::dpi(percent)));
        }
        let saved = (percent != self.controls.auto_display).then_some(percent);
        let Controls {
            preferences, path, ..
        } = &mut self.controls;
        if preferences.display_scale != saved {
            let _ = preferences.save_display_scale(path, saved);
        }
    }

    /// Show a window, the rest of its app and everything they own at a
    /// new output scale. Main windows keep their local size, so the remote
    /// app gets more or less room; popups keep theirs and grow or shrink.
    fn set_zoom(&mut self, id: u32, percent: u16) {
        let percent = percent.clamp(zoom::MIN, zoom::MAX);
        let Some(app) = self.windows.get(&id).map(|w| w.info.app.clone()) else {
            return;
        };
        let mut ids: BTreeSet<u32> = self
            .windows
            .iter()
            .filter(|(key, w)| **key == id || (app.is_some() && w.info.app == app))
            .map(|(key, _)| *key)
            .collect();
        loop {
            let owned: Vec<u32> = self
                .windows
                .iter()
                .filter(|(key, w)| {
                    !ids.contains(key) && w.info.parent.is_some_and(|p| ids.contains(&p))
                })
                .map(|(key, _)| *key)
                .collect();
            if owned.is_empty() {
                break;
            }
            ids.extend(owned);
        }
        let factor = zoom::factor(percent);
        // Owners first, so popups are placed against their new scale.
        let (popups, others): (Vec<u32>, Vec<u32>) = ids
            .into_iter()
            .partition(|id| self.windows.get(id).is_some_and(|w| w.info.popup));
        for id in others.into_iter().chain(popups) {
            let Some(w) = self.windows.get_mut(&id) else {
                continue;
            };
            w.zoom = factor;
            w.window.request_redraw();
            if w.info.popup {
                let size = zoom::local((w.info.w, w.info.h), factor);
                let _ = w
                    .window
                    .request_inner_size(PhysicalSize::new(size.0, size.1));
                let info = w.info.clone();
                if let Some(at) = self.popup_position(&info)
                    && let Some(w) = self.windows.get(&id)
                {
                    w.window.set_outer_position(at);
                }
                continue;
            }
            let next = zoom::remote(w.window.inner_size().into(), factor);
            if w.resize.request((w.info.w, w.info.h), next) {
                self.send(Input::Resize(id, next.0, next.1));
            }
            self.align(id, true);
        }
        if let Some(app) = app {
            // The choice still applies to this session if the settings
            // folder is read-only.
            let Controls {
                preferences, path, ..
            } = &mut self.controls;
            let _ = preferences.save_zoom(path, &app, percent);
        }
    }

    // Show where the menu is when there is no title bar to look for.
    pub(super) fn remind_menu(&mut self, id: u32) {
        let hidden = self.windows.get(&id).is_some_and(|w| w.chrome.undecorated);
        if hidden && self.controls.menu.is_none() {
            let stage = Stage::Reminder(Instant::now() + REMINDER);
            self.set_menu(Some(Menu::new(id, stage)));
        }
    }

    pub(super) fn forget_controls(&mut self, id: u32) {
        self.controls.menu.take_if(|m| m.window == id);
        self.controls.local_cursor.take_if(|(w, _)| *w == id);
        // Its remaining release events will never arrive.
        if self.windows.is_empty() {
            self.controls.held.clear();
            self.controls.local.clear();
            self.controls.typed.clear();
        }
    }

    /// Apply finished delays and return the next one.
    pub(super) fn tick_menu(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let menu = self.controls.menu.as_mut()?;
        let id = menu.window;
        match menu.stage {
            Stage::Near(Some(at)) if at <= now => {
                menu.stage = Stage::Open(None);
                if let Some(w) = self.windows.get(&id) {
                    w.window.request_redraw();
                }
                self.pointer(id);
            }
            Stage::Open(Some(at)) | Stage::Reminder(at) if at <= now => self.set_menu(None),
            _ => {}
        }
        match self.controls.menu.as_ref()?.stage {
            Stage::Near(at) | Stage::Open(at) => at,
            Stage::Reminder(at) => Some(at),
        }
    }

    /// Requests from a remote title bar. Only the window in use may change
    /// its own frame, and a move needs a button that is still down.
    pub(super) fn window_action(&mut self, id: u32, action: WindowAction) {
        let Some(w) = self.windows.get(&id) else {
            return;
        };
        if w.info.popup || !w.window.has_focus() {
            return;
        }
        let dragging = self.controls.held.contains(&MouseButton::Left);
        let full = w.window.fullscreen().is_some();
        match action {
            WindowAction::Move if dragging && !full => {
                let _ = w.window.drag_window();
            }
            WindowAction::Resize(edge) if dragging && !full && !w.window.is_maximized() => {
                use ResizeDirection::*;
                let edges = [
                    NorthWest, North, NorthEast, East, SouthEast, South, SouthWest, West,
                ];
                if let Some(edge) = edges.get(usize::from(edge)) {
                    let _ = w.window.drag_resize_window(*edge);
                }
            }
            WindowAction::Minimize => w.window.set_minimized(true),
            WindowAction::Maximize(on) if !full => w
                .window
                .set_maximized(on.unwrap_or_else(|| !w.window.is_maximized())),
            WindowAction::Fullscreen(on) => w.set_fullscreen(on.unwrap_or(!full)),
            _ => {}
        }
    }
}

#[test]
fn remote_gui_resize_edges_cover_the_border_but_not_the_content() {
    use ResizeDirection::*;
    let at = |x, y| resize_edge((800, 600), 1., (x, y));
    for (x, y, edge) in [
        (0., 0., NorthWest),
        (400., 1., North),
        (799., 10., NorthEast),
        (799., 300., East),
        (790., 599., SouthEast),
        (400., 598., South),
        (3., 590., SouthWest),
        (2., 300., West),
    ] {
        assert_eq!(at(x, y), Some(edge), "{x}, {y}");
    }
    assert_eq!(at(10., 10.), None);
    assert_eq!(at(400., 300.), None);
    assert_eq!(at(-1., 300.), None);
    assert_eq!(resize_edge((800, 600), 2., (9., 300.)), Some(West));
}

#[test]
fn remote_gui_title_bar_is_hidden_unless_chosen_for_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new").join("remote-gui.json");
    let window = |app: &str| Window {
        id: 1,
        title: String::new(),
        x: 0,
        y: 0,
        w: 800,
        h: 600,
        popup: false,
        parent: None,
        app: Some(app.into()),
    };
    let mut first = Preferences::load(&path);
    let mut second = Preferences::load(&path);
    assert!(first.hides_title_bar(&window("code-oss")));
    // Servers that don't report an app name get the same default.
    let unnamed = Window {
        app: None,
        ..window("")
    };
    assert!(first.hides_title_bar(&unnamed));
    for other in [
        Window {
            parent: Some(2),
            ..window("code-oss")
        },
        Window {
            popup: true,
            ..window("code-oss")
        },
    ] {
        assert!(!first.hides_title_bar(&other));
    }
    first.save_title_bar(&path, "code-oss", true).unwrap();
    second.save_title_bar(&path, "firefox", true).unwrap();
    let saved = Preferences::load(&path);
    assert!(!saved.hides_title_bar(&window("code-oss")));
    assert!(!saved.hides_title_bar(&window("firefox")));
    first.save_title_bar(&path, "code-oss", false).unwrap();
    let saved = Preferences::load(&path);
    assert!(saved.hides_title_bar(&window("code-oss")));
    assert!(!saved.hides_title_bar(&window("firefox")));
    std::fs::write(&path, "not json").unwrap();
    assert!(Preferences::load(&path).hides_title_bar(&window("firefox")));
}

#[test]
fn remote_gui_output_scale_is_kept_per_app_alongside_title_bars() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("remote-gui.json");
    let window = |app: Option<&str>| Window {
        id: 1,
        title: String::new(),
        x: 0,
        y: 0,
        w: 800,
        h: 600,
        popup: false,
        parent: None,
        app: app.map(Into::into),
    };
    let mut first = Preferences::load(&path);
    let mut second = Preferences::load(&path);
    assert_eq!(first.zoom(&window(Some("code-oss"))), 1.);
    first.save_zoom(&path, "code-oss", 150).unwrap();
    second.save_title_bar(&path, "firefox", true).unwrap();
    second.save_zoom(&path, "firefox", 135).unwrap();
    let saved = Preferences::load(&path);
    assert_eq!(saved.zoom(&window(Some("code-oss"))), 1.5);
    assert_eq!(saved.zoom(&window(Some("firefox"))), 1.35);
    assert!(!saved.hides_title_bar(&window(Some("firefox"))));
    assert_eq!(saved.zoom(&window(None)), 1.);
    // Back to 100% leaves no entry, and a hand-edited value is bounded.
    first.save_zoom(&path, "code-oss", 100).unwrap();
    assert!(!Preferences::load(&path).zoom.contains_key("code-oss"));
    std::fs::write(&path, r#"{"zoom": {"code-oss": 5000}}"#).unwrap();
    assert_eq!(Preferences::load(&path).zoom(&window(Some("code-oss"))), 4.);
    // The display scale is one value for the whole display.
    first.save_display_scale(&path, Some(150)).unwrap();
    second.save_zoom(&path, "firefox", 125).unwrap();
    let saved = Preferences::load(&path);
    assert_eq!(saved.display_scale, Some(150));
    assert_eq!(saved.zoom(&window(Some("firefox"))), 1.25);
    first.save_display_scale(&path, None).unwrap();
    assert_eq!(Preferences::load(&path).display_scale, None);
}
