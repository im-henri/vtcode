//! Layout and drawing of the window menu at the top edge. It is painted
//! over the remote pixels, so opening it never changes window focus.
use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont};
use std::sync::OnceLock;

use super::zoom;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Drag,
    Minimize,
    Maximize,
    Close,
    TitleBar,
    OnTop,
    Fullscreen,
    Clipboard,
    Screenshot,
    // A scale setting: a field for any value, and preset percentages.
    Field(Scale),
    Preset(Scale, u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    // The DPI that remote apps draw at, like the system scale setting.
    Display,
    // Remote pixels shown larger or smaller.
    Output,
}

/// Everything the menu displays, apart from the pointer.
pub struct View {
    pub title: String,
    pub title_bar: bool,
    pub on_top: bool,
    pub fullscreen: bool,
    pub maximized: bool,
    // None when the connection was started without clipboard shortcuts.
    pub clipboard: Option<bool>,
    pub dark: bool,
    // Both scales in percent, and the digits typed so far while editing.
    pub display: u16,
    pub zoom: u16,
    pub editing: Option<(Scale, String)>,
    pub hover: Option<Item>,
    // Only the grip is shown until the pointer rests on the edge.
    pub open: bool,
}

impl View {
    fn value(&self, setting: Scale) -> u16 {
        match setting {
            Scale::Display => self.display,
            Scale::Output => self.zoom,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(self, x: f32, y: f32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }

    fn inset(self, by: f32) -> Self {
        Self {
            x: self.x + by,
            y: self.y + by,
            w: self.w - 2. * by,
            h: self.h - 2. * by,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Zone {
    Away,
    // Close enough to show where the menu is.
    Near,
    // Resting here opens the menu.
    Edge,
}

const WIDTH: f32 = 272.;
const HEADER: f32 = 36.;
const ROW: f32 = 30.;
const PAD: f32 = 5.;
const GAP: f32 = 9.;
const TEXT: f32 = 13.;
// Many apps read the DPI only when they start.
const NOTE: &str = "Some apps need a restart to apply this";
const NOTE_ROW: f32 = 20.;
const NOTE_TEXT: f32 = 11.;

pub struct Layout {
    pub rect: Rect,
    pub items: Vec<(Item, Rect)>,
    gaps: [f32; 2],
    // Top of the restart note under the display scale presets. Windows just
    // too short for it keep the rest of the menu.
    note: Option<f32>,
}

impl Layout {
    /// None if the window has no room for the whole menu.
    pub fn new(size: (u32, u32), scale: f32, clipboard: bool) -> Option<Self> {
        let rows = 8 + u32::from(clipboard);
        let w = (WIDTH * scale).round();
        let mut h = ((HEADER + 2. * PAD + 2. * GAP + ROW * rows as f32) * scale).round();
        let margin = 12. * scale;
        let note_height = (NOTE_ROW * scale).round();
        let has_note = size.1 as f32 >= h + note_height + margin;
        if has_note {
            h += note_height;
        }
        if (size.0 as f32) < w + 2. * margin || (size.1 as f32) < h + margin {
            return None;
        }
        let rect = Rect {
            x: ((size.0 as f32 - w) / 2.).round(),
            y: 0.,
            w,
            h,
        };
        let header = HEADER * scale;
        let mut items = Vec::with_capacity(24);
        let button = 38. * scale;
        for (i, item) in [Item::Close, Item::Maximize, Item::Minimize]
            .into_iter()
            .enumerate()
        {
            items.push((
                item,
                Rect {
                    x: rect.x + rect.w - button * (i + 1) as f32,
                    y: 0.,
                    w: button,
                    h: header,
                },
            ));
        }
        items.push((
            Item::Drag,
            Rect {
                w: rect.w - 3. * button,
                h: header,
                ..rect
            },
        ));
        let row = |y| Rect {
            x: rect.x + PAD * scale,
            y,
            w: rect.w - 2. * PAD * scale,
            h: ROW * scale,
        };
        let mut y = header + PAD * scale;
        let mut gaps = [0.; 2];
        let mut note = None;
        for item in [Item::TitleBar, Item::OnTop, Item::Fullscreen] {
            items.push((item, row(y)));
            y += ROW * scale;
        }
        gaps[0] = y + GAP * scale / 2.;
        y += GAP * scale;
        for setting in [Scale::Display, Scale::Output] {
            items.push((Item::Field(setting), row(y)));
            y += ROW * scale;
            let presets = row(y);
            let space = 4. * scale;
            let n = zoom::PRESETS.len() as f32;
            let chip = (presets.w - space * (n - 1.)) / n;
            for (i, percent) in zoom::PRESETS.into_iter().enumerate() {
                items.push((
                    Item::Preset(setting, percent),
                    Rect {
                        x: presets.x + i as f32 * (chip + space),
                        w: chip,
                        ..presets
                    },
                ));
            }
            y += ROW * scale;
            if setting == Scale::Display && has_note {
                note = Some(y);
                y += note_height;
            }
        }
        gaps[1] = y + GAP * scale / 2.;
        y += GAP * scale;
        let tools = [Item::Clipboard, Item::Screenshot];
        for item in tools
            .into_iter()
            .filter(|i| clipboard || *i != Item::Clipboard)
        {
            items.push((item, row(y)));
            y += ROW * scale;
        }
        Some(Self {
            rect,
            items,
            gaps,
            note,
        })
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Item> {
        self.items
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(item, _)| *item)
    }
}

pub fn zone(width: u32, scale: f32, x: f32, y: f32) -> Zone {
    let from_center = (x - width as f32 / 2.).abs();
    if y < 0. || from_center > 110. * scale {
        Zone::Away
    } else if y < 6. * scale {
        Zone::Edge
    } else if y < 22. * scale {
        Zone::Near
    } else {
        Zone::Away
    }
}

struct Palette {
    background: u32,
    border: u32,
    text: u32,
    muted: u32,
    hover: u32,
    accent: u32,
}

const DARK: Palette = Palette {
    background: 0x26272b,
    border: 0x45474e,
    text: 0xf0f0f2,
    muted: 0xa9abb3,
    hover: 0x3b3d44,
    accent: 0x62b5f5,
};
const LIGHT: Palette = Palette {
    background: 0xfbfbfc,
    border: 0xc6c8ce,
    text: 0x1d1e21,
    muted: 0x63666e,
    hover: 0xe7e8ec,
    accent: 0x0067c0,
};

fn fonts() -> &'static [FontArc] {
    static FONTS: OnceLock<Vec<FontArc>> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut fonts = Vec::new();
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("WINDIR")
            && let Ok(data) = std::fs::read(std::path::Path::new(&root).join("Fonts/segoeui.ttf"))
            && let Ok(font) = FontArc::try_from_vec(data)
        {
            fonts.push(font);
        }
        if let Ok(font) =
            FontArc::try_from_slice(include_bytes!("../../../assets/remote-gui-menu.ttf"))
        {
            fonts.push(font);
        }
        fonts
    })
}

fn glyph(ch: char) -> Option<(&'static FontArc, GlyphId)> {
    [ch, '?'].into_iter().find_map(|ch| {
        fonts()
            .iter()
            .map(|f| (f, f.glyph_id(ch)))
            .find(|(_, id)| id.0 != 0)
    })
}

// ab_glyph scales by line height. Convert from the usual em size so
// different fonts come out equally large.
fn em(font: &FontArc, size: f32) -> PxScale {
    PxScale::from(font.height_unscaled() / font.units_per_em().unwrap_or(1000.) * size)
}

fn advance(ch: char, size: f32) -> f32 {
    glyph(ch).map_or(0., |(font, id)| {
        font.as_scaled(em(font, size)).h_advance(id)
    })
}

fn width_of(text: &str, size: f32) -> f32 {
    text.chars().map(|c| advance(c, size)).sum()
}

/// Shorten text to a pixel width, ending it with an ellipsis.
fn fit(text: &str, size: f32, width: f32) -> String {
    if width_of(text, size) <= width {
        return text.into();
    }
    let mut used = advance('…', size);
    let mut out = String::new();
    for ch in text.chars() {
        used += advance(ch, size);
        if used > width {
            break;
        }
        out.push(ch);
    }
    format!("{}…", out.trim_end())
}

struct Canvas<'a> {
    pixels: &'a mut [u32],
    width: usize,
    height: usize,
}

impl Canvas<'_> {
    fn blend(&mut self, x: i32, y: i32, color: u32, alpha: f32) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let pixel = &mut self.pixels[y as usize * self.width + x as usize];
        let a = (alpha.clamp(0., 1.) * 256.) as u32;
        let mix = |shift: u32| {
            let old = (*pixel >> shift) & 0xff;
            let new = (color >> shift) & 0xff;
            ((old * (256 - a) + new * a) >> 8) << shift
        };
        *pixel = mix(16) | mix(8) | mix(0);
    }

    // Paint from a coverage function of pixel centers.
    fn shade(&mut self, area: Rect, color: u32, alpha: impl Fn(f32, f32) -> f32) {
        let left = area.x.floor().max(0.) as i32;
        let top = area.y.floor().max(0.) as i32;
        let right = ((area.x + area.w).ceil() as i32).min(self.width as i32);
        let bottom = ((area.y + area.h).ceil() as i32).min(self.height as i32);
        for y in top..bottom {
            for x in left..right {
                let a = alpha(x as f32 + 0.5, y as f32 + 0.5);
                if a > 0. {
                    self.blend(x, y, color, a);
                }
            }
        }
    }

    fn round_rect(&mut self, r: Rect, radius: f32, color: u32) {
        self.shade(r, color, |x, y| 0.5 - distance(r, radius, x, y));
    }

    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), width: f32, color: u32) {
        let area = Rect {
            x: ax.min(bx),
            y: ay.min(by),
            w: (ax - bx).abs(),
            h: (ay - by).abs(),
        }
        .inset(-width - 1.);
        let (dx, dy) = (bx - ax, by - ay);
        self.shade(area, color, |x, y| {
            let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
            let near = (x - ax - t * dx).hypot(y - ay - t * dy);
            width / 2. + 0.5 - near
        });
    }

    fn ring(&mut self, (cx, cy): (f32, f32), radius: f32, width: f32, color: u32) {
        let area = Rect {
            x: cx - radius,
            y: cy - radius,
            w: 2. * radius,
            h: 2. * radius,
        }
        .inset(-width - 1.);
        self.shade(area, color, |x, y| {
            width / 2. + 0.5 - ((x - cx).hypot(y - cy) - radius).abs()
        });
    }

    fn text(&mut self, text: &str, mut x: f32, middle: f32, size: f32, color: u32) {
        let baseline = (middle + size * 0.35).round();
        for ch in text.chars() {
            let Some((font, id)) = glyph(ch) else {
                continue;
            };
            let scale = em(font, size);
            let placed = id.with_scale_and_position(scale, ab_glyph::point(x, baseline));
            if let Some(outline) = font.outline_glyph(placed) {
                let origin = outline.px_bounds().min;
                outline.draw(|gx, gy, a| {
                    self.blend(
                        origin.x as i32 + gx as i32,
                        origin.y as i32 + gy as i32,
                        color,
                        a,
                    )
                });
            }
            x += font.as_scaled(scale).h_advance(id);
        }
    }
}

// Signed distance to the outline of a rounded rectangle.
fn distance(r: Rect, radius: f32, x: f32, y: f32) -> f32 {
    let qx = (x - r.x - r.w / 2.).abs() - r.w / 2. + radius;
    let qy = (y - r.y - r.h / 2.).abs() - r.h / 2. + radius;
    qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - radius
}

pub fn paint(pixels: &mut [u32], size: (u32, u32), scale: f32, view: &View) {
    let Some(layout) = Layout::new(size, scale, view.clipboard.is_some()) else {
        return;
    };
    let mut c = Canvas {
        pixels,
        width: size.0 as usize,
        height: size.1 as usize,
    };
    let p = if view.dark { &DARK } else { &LIGHT };
    if !view.open {
        let grip = Rect {
            x: size.0 as f32 / 2. - 32. * scale,
            y: 2. * scale,
            w: 64. * scale,
            h: 5. * scale,
        };
        c.round_rect(grip.inset(-scale), 3.5 * scale, p.background);
        c.round_rect(grip, 2.5 * scale, p.muted);
        return;
    }
    // The panel hangs from the top edge, so its upper corners are cut off.
    let radius = 8. * scale;
    let panel = Rect {
        y: -2. * radius,
        h: layout.rect.h + 2. * radius,
        ..layout.rect
    };
    let blur = 10. * scale;
    c.shade(panel.inset(-blur), 0, |x, y| {
        let d = distance(panel, radius, x, y);
        0.3 * (1. - d.max(0.) / blur).max(0.).powi(2)
    });
    c.round_rect(panel, radius, p.border);
    let edge = scale.round().max(1.);
    c.round_rect(panel.inset(edge), radius - edge, p.background);

    let size = TEXT * scale;
    let stroke = 1.2 * scale;
    for &(item, r) in &layout.items {
        let hover = view.hover == Some(item);
        let middle = r.y + r.h / 2.;
        let center = r.x + r.w / 2.;
        let (label, checked) = match item {
            Item::Drag => {
                // Two columns of dots mark the part that moves the window.
                for i in 0..6 {
                    let dot = Rect {
                        x: r.x + (13. + 5. * (i % 2) as f32) * scale,
                        y: middle + (5. * (i / 2) as f32 - 6.25) * scale,
                        w: 2.5 * scale,
                        h: 2.5 * scale,
                    };
                    let color = if hover { p.text } else { p.muted };
                    c.round_rect(dot, 1.25 * scale, color);
                }
                let left = 30. * scale;
                let title = fit(&view.title, size, r.w - left - 6. * scale);
                c.text(&title, r.x + left, middle, size, p.muted);
                continue;
            }
            Item::Minimize | Item::Maximize | Item::Close => {
                let close = item == Item::Close;
                if hover {
                    let fill = if close { 0xc42b1c } else { p.hover };
                    c.round_rect(r.inset(4. * scale), 4. * scale, fill);
                }
                let color = if close && hover { 0xffffff } else { p.text };
                let d = 4.5 * scale;
                let mut square = |x: f32, y: f32, d: f32| {
                    let (l, t, r, b) = (x - d, y - d, x + d, y + d);
                    for (from, to) in [
                        ((l, t), (r, t)),
                        ((r, t), (r, b)),
                        ((r, b), (l, b)),
                        ((l, b), (l, t)),
                    ] {
                        c.line(from, to, stroke, color);
                    }
                };
                match item {
                    Item::Minimize => {
                        c.line((center - d, middle), (center + d, middle), stroke, color)
                    }
                    Item::Maximize if view.maximized => {
                        let o = 1.5 * scale;
                        square(center - o, middle + o, d - o);
                        let (l, t) = (center - d + 2. * o, middle - d);
                        let (r, b) = (center + d, middle + d - 2. * o);
                        c.line((l, t), (r, t), stroke, color);
                        c.line((r, t), (r, b), stroke, color);
                    }
                    Item::Maximize => square(center, middle, d),
                    _ => {
                        c.line(
                            (center - d, middle - d),
                            (center + d, middle + d),
                            stroke,
                            color,
                        );
                        c.line(
                            (center + d, middle - d),
                            (center - d, middle + d),
                            stroke,
                            color,
                        );
                    }
                }
                continue;
            }
            Item::Field(setting) => {
                let typed = view
                    .editing
                    .as_ref()
                    .filter(|(s, _)| *s == setting)
                    .map(|(_, t)| t);
                let editing = typed.is_some();
                if hover && !editing {
                    c.round_rect(r, 4. * scale, p.hover);
                }
                // An icon in the column where the others have checks.
                let label = match setting {
                    Scale::Display => {
                        // A monitor on its stand.
                        let (l, t) = (r.x + 7.5 * scale, middle - 6. * scale);
                        let (rt, b) = (l + 13. * scale, t + 9. * scale);
                        for (from, to) in [
                            ((l, t), (rt, t)),
                            ((rt, t), (rt, b)),
                            ((rt, b), (l, b)),
                            ((l, b), (l, t)),
                        ] {
                            c.line(from, to, stroke, p.text);
                        }
                        let mid = (l + rt) / 2.;
                        c.line((mid, b), (mid, b + 3. * scale), stroke, p.text);
                        let foot = b + 3.5 * scale;
                        c.line(
                            (mid - 3.5 * scale, foot),
                            (mid + 3.5 * scale, foot),
                            stroke,
                            p.text,
                        );
                        "Display scale"
                    }
                    Scale::Output => {
                        // A magnifier.
                        let glass = (r.x + 14. * scale, middle - 1.5 * scale);
                        c.ring(glass, 4. * scale, stroke, p.text);
                        c.line(
                            (glass.0 + 3. * scale, glass.1 + 3. * scale),
                            (glass.0 + 6.5 * scale, glass.1 + 6.5 * scale),
                            1.6 * scale,
                            p.text,
                        );
                        "Output scale"
                    }
                };
                let value = view.value(setting);
                c.text(label, r.x + 30. * scale, middle, size, p.text);
                let field = Rect {
                    x: r.x + r.w - 66. * scale,
                    y: r.y + 4. * scale,
                    w: 62. * scale,
                    h: r.h - 8. * scale,
                };
                let border = if editing { p.accent } else { p.border };
                c.round_rect(field, 4. * scale, border);
                c.round_rect(field.inset(edge), 4. * scale - edge, p.background);
                // Until something is typed, the current value is a hint
                // after the caret.
                let (digits, color) = match typed {
                    Some(typed) if !typed.is_empty() => (typed.clone(), p.text),
                    Some(_) => (value.to_string(), p.muted),
                    None => (value.to_string(), p.text),
                };
                let hint = typed.is_some_and(String::is_empty);
                let caret = if editing { 3. * scale } else { 0. };
                let total = width_of(&digits, size) + caret + width_of("%", size);
                let mut x = field.x + (field.w - total) / 2.;
                let mut caret_at = None;
                if hint {
                    caret_at = Some(x);
                    x += caret;
                }
                c.text(&digits, x, middle, size, color);
                x += width_of(&digits, size);
                if editing && !hint {
                    caret_at = Some(x);
                    x += caret;
                }
                c.text("%", x, middle, size, p.muted);
                if let Some(at) = caret_at {
                    let at = (at + 1.5 * scale).round();
                    c.line(
                        (at, middle - 7. * scale),
                        (at, middle + 7. * scale),
                        scale,
                        p.text,
                    );
                }
                continue;
            }
            Item::Preset(setting, percent) => {
                let chip = Rect {
                    y: r.y + 2. * scale,
                    h: r.h - 4. * scale,
                    ..r
                };
                let chosen = view.value(setting) == percent;
                if chosen {
                    c.round_rect(chip, 4. * scale, p.accent);
                    let fill = if hover { p.hover } else { p.background };
                    c.round_rect(chip.inset(edge), 4. * scale - edge, fill);
                } else if hover {
                    c.round_rect(chip, 4. * scale, p.hover);
                }
                let label = format!("{percent}%");
                let x = chip.x + (chip.w - width_of(&label, size)) / 2.;
                let color = if chosen { p.accent } else { p.text };
                c.text(&label, x, middle, size, color);
                continue;
            }
            Item::TitleBar => ("Show title bar", view.title_bar),
            Item::OnTop => ("Always on top", view.on_top),
            Item::Fullscreen => ("Full screen", view.fullscreen),
            Item::Clipboard => ("Clipboard shortcuts", view.clipboard == Some(true)),
            Item::Screenshot => ("Copy screenshot to clipboard", false),
        };
        if hover {
            c.round_rect(r, 4. * scale, p.hover);
        }
        if checked {
            let x = r.x + 10. * scale;
            let width = 1.7 * scale;
            let corner = (x + 3.5 * scale, middle + 3.5 * scale);
            c.line((x, middle), corner, width, p.accent);
            c.line(
                corner,
                (x + 10. * scale, middle - 4. * scale),
                width,
                p.accent,
            );
        }
        c.text(label, r.x + 30. * scale, middle, size, p.text);
    }
    if let Some(top) = layout.note {
        // In the label column, close to the presets it belongs to.
        let left = layout.rect.x + (PAD + 30.) * scale;
        let size = NOTE_TEXT * scale;
        let room = layout.rect.x + layout.rect.w - 2. * PAD * scale - left;
        let middle = top + 8. * scale;
        c.text(&fit(NOTE, size, room), left, middle, size, p.muted);
    }
    for y in [HEADER * scale, layout.gaps[0], layout.gaps[1]] {
        let line = Rect {
            x: layout.rect.x + edge,
            y: y.round(),
            w: layout.rect.w - 2. * edge,
            h: edge,
        };
        c.shade(line, p.border, |_, _| 0.7);
    }
}

#[test]
fn remote_gui_menu_layout_covers_every_item_once_and_needs_room() {
    for scale in [1., 1.25, 1.5, 2.] {
        for clipboard in [false, true] {
            let layout = Layout::new((1200, 800), scale, clipboard).unwrap();
            assert_eq!(layout.items.len(), 20 + usize::from(clipboard));
            for (i, (item, r)) in layout.items.iter().enumerate() {
                let (x, y) = (r.x + r.w / 2., r.y + r.h / 2.);
                assert_eq!(layout.hit(x, y), Some(*item));
                assert!(layout.rect.contains(x, y));
                assert!(r.y + r.h <= layout.rect.h + 0.5);
                for (_, other) in &layout.items[i + 1..] {
                    assert!(!other.contains(x, y));
                }
            }
            assert_eq!(layout.hit(layout.rect.x - 1., 5.), None);
            let (w, h) = (layout.rect.w as u32, layout.rect.h as u32);
            assert!(Layout::new((w, 800), scale, clipboard).is_none());
            // A window too short for the restart note still gets the menu.
            let short = Layout::new((1200, h), scale, clipboard).unwrap();
            assert!(layout.note.is_some() && short.note.is_none());
            assert_eq!(short.items.len(), layout.items.len());
            let h = short.rect.h as u32;
            assert!(Layout::new((1200, h), scale, clipboard).is_none());
        }
    }
}

#[test]
fn remote_gui_menu_restart_note_fits_in_every_font() {
    let room = WIDTH - 3. * PAD - 30.;
    assert_eq!(fit(NOTE, NOTE_TEXT, room), NOTE);
    for font in fonts() {
        let font = font.as_scaled(em(font, NOTE_TEXT));
        assert!(NOTE.chars().all(|c| font.glyph_id(c).0 != 0));
        let width: f32 = NOTE.chars().map(|c| font.h_advance(font.glyph_id(c))).sum();
        assert!(width <= room, "{width} > {room}");
    }
}

#[test]
fn remote_gui_menu_zone_is_a_thin_strip_at_the_top_middle() {
    assert_eq!(zone(1000, 1., 500., 0.), Zone::Edge);
    assert_eq!(zone(1000, 1., 500., 12.), Zone::Near);
    assert_eq!(zone(1000, 1., 500., 30.), Zone::Away);
    assert_eq!(zone(1000, 1., 300., 0.), Zone::Away);
    assert_eq!(zone(1000, 2., 300., 11.), Zone::Edge);
}

#[test]
fn remote_gui_menu_paints_inside_the_window_and_shortens_titles() {
    let (w, h) = (400u32, 380u32);
    let before = vec![0x808080; (w * h) as usize];
    for open in [false, true] {
        let mut pixels = before.clone();
        let view = View {
            title: "A very long window title — 日本語 that cannot fit".into(),
            title_bar: true,
            on_top: false,
            fullscreen: false,
            maximized: true,
            clipboard: Some(true),
            dark: true,
            display: 125,
            zoom: 150,
            editing: open.then(|| (Scale::Display, "12".into())),
            hover: Some(Item::Close),
            open,
        };
        paint(&mut pixels, (w, h), 1., &view);
        assert_ne!(pixels, before);
        // The rest of the window stays untouched.
        assert_eq!(pixels[(370 * w) as usize..], before[(370 * w) as usize..]);
        assert_eq!(pixels[(100 * w) as usize], before[0]);
    }
    let short = fit("A very long window title", 13., 60.);
    assert!(short.ends_with('…') && short.chars().count() < 14);
    assert_eq!(fit("Short", 13., 200.), "Short");
}
