//! Length-delimited controls and binary display patches. Never trust a
//! peer-supplied size for an allocation or a slice.
use super::*;
use serde::de::DeserializeOwned;

#[path = "codec.rs"]
pub mod codec;

pub const MAX_DIM: u16 = 8192;
pub const MAX_PIXELS: usize = 32 * 1024 * 1024;
pub const MAX_CLIP: usize = 1024 * 1024;
pub const MAX_BLOCK: usize = 1024 * 1024;
pub const ICON_SIZE: u16 = 64;
const MAX_CONTROL: usize = MAX_CLIP * 6 + 64;
const VERSION: u8 = 5;
#[derive(Clone, Serialize, Deserialize)]
pub struct Hello {
    version: u8,
    error: Option<String>,
    // Older v5 viewers ignore this field and never request icon updates.
    #[serde(default)]
    pub window_icons: bool,
    #[serde(default)]
    pub compact_pointer: bool,
    #[serde(default)]
    pub manual_clipboard: bool,
    #[serde(default)]
    pub window_actions: bool,
    // Understands Adaptive and Visible.
    #[serde(default)]
    pub adaptive: bool,
}
impl Hello {
    pub fn new(error: Option<String>) -> Self {
        Self {
            version: VERSION,
            error,
            window_icons: true,
            compact_pointer: true,
            manual_clipboard: true,
            window_actions: true,
            adaptive: true,
        }
    }
    pub fn check(self) -> io::Result<()> {
        self.check_for_viewer(false)
    }

    pub fn check_for_viewer(self, clipboard: bool) -> io::Result<()> {
        if self.version != VERSION {
            return Err(io::Error::other(
                "Mismatched GUI versions. Update both VTCode installations.",
            ));
        }
        if let Some(msg) = self.error {
            return Err(io::Error::other(
                msg.chars()
                    .filter(|c| !c.is_control())
                    .take(500)
                    .collect::<String>(),
            ));
        }
        if clipboard && !self.manual_clipboard {
            return Err(io::Error::other(
                "Update VTCode on the remote host to use manual copy and paste, or turn off the GUI clipboard.",
            ));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Window {
    pub id: u32,
    pub title: String,
    pub x: i16,
    pub y: i16,
    pub w: u16,
    pub h: u16,
    pub popup: bool,
    pub parent: Option<u32>,
    // The WM_CLASS of the application. Older servers don't report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}
// What an app's own title bar can ask of the local window. Only sent to
// viewers that opted in. None toggles the state.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum WindowAction {
    Move,
    // Clockwise from the top left corner, as in _NET_WM_MOVERESIZE.
    Resize(u8),
    Minimize,
    Maximize(Option<bool>),
    Fullscreen(Option<bool>),
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Area {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}
impl Area {
    pub fn bytes(self) -> usize {
        usize::from(self.w) * usize::from(self.h) * 4
    }
    pub fn fits(self, w: u16, h: u16) -> bool {
        self.w > 0
            && self.h > 0
            && self.bytes() <= MAX_BLOCK
            && self.x.checked_add(self.w).is_some_and(|end| end <= w)
            && self.y.checked_add(self.h).is_some_and(|end| end <= h)
    }
}
pub fn dimensions(w: u16, h: u16) -> bool {
    w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM && usize::from(w) * usize::from(h) <= MAX_PIXELS
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Update {
    Show(Window),
    Hide(u32),
    Action(u32, WindowAction),
    // A standalone compressed RGBA image follows this control. All zero
    // dimensions and length restore the inherited or built-in icon.
    Icon {
        id: u32,
        width: u16,
        height: u16,
        len: u32,
    },
    #[serde(skip)]
    Pixels,
    Present(u64),
    Copied(u64, String),
    Cursor(Cursor),
    CursorRef(u8),
    // A cursor whose compressed shape follows. Read as an ordinary Cursor.
    CursorImage {
        width: u16,
        height: u16,
        x: u16,
        y: u16,
        len: u32,
    },
    // The next batch starts a new compression history of full length.
    Restart,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub width: u16,
    pub height: u16,
    pub x: u16,
    pub y: u16,
    pub argb: Vec<u32>,
}

// Indices count full cursor messages backwards, never references. The
// viewer can safely receive full shapes even before the opt-in arrives.
pub fn remember_cursor<T>(cache: &mut Vec<T>, cursor: T) {
    cache.truncate(15);
    cache.insert(0, cursor);
}
#[cfg(any(test, target_os = "linux"))]
impl Cursor {
    pub fn send(
        self,
        out: &mut impl Write,
        cache: &mut Option<Vec<Self>>,
        adaptive: bool,
    ) -> io::Result<()> {
        if let Some(cache) = cache {
            if let Some(index) = cache.iter().position(|c| *c == self) {
                return send(out, &Update::CursorRef(index as u8));
            }
            remember_cursor(cache, self.clone());
        }
        if !adaptive {
            return send(out, &Update::Cursor(self));
        }
        let bytes: Vec<u8> = self.argb.iter().flat_map(|p| p.to_le_bytes()).collect();
        let packed = zstd::bulk::compress(&bytes, 3)?;
        let image = Update::CursorImage {
            width: self.width,
            height: self.height,
            x: self.x,
            y: self.y,
            len: packed.len() as u32,
        };
        send(out, &image)?;
        out.write_all(&packed)
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Input {
    WindowIcons,
    CacheCursors,
    WindowActions,
    // The viewer reads every patch format, previews and a long history.
    Adaptive,
    // A minimized window needs no pixels until it is shown again.
    Visible(u32, bool),
    // The local window is maximized or covers the whole screen.
    State(u32, bool, bool),
    Dpi(u16),
    Ack(u64),
    Receipt(u64),
    Focus(u32, bool),
    Resize(u32, u16, u16),
    Move(u32, i32, i32),
    Close(u32),
    Point(u32, u16, u16),
    Button(u32, u16, u16, u8, bool),
    Wheel(u32, u16, u16, u8, u8),
    Key(u32, u8, bool, Option<char>),
    // Each transfer carries the initiating key press. Key releases still
    // travel as normal Key events. Only Copy authorizes a matching reply.
    Copy(u32, u8, u64),
    Paste(u32, u8, String),
}
fn prefix(r: &mut impl Read) -> io::Result<u32> {
    let mut prefix = [0; 4];
    r.read_exact(&mut prefix)?;
    Ok(u32::from_be_bytes(prefix))
}
pub fn read<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<T> {
    let len = prefix(r)?;
    control(r, len as usize)
}
fn control<T: DeserializeOwned>(r: &mut impl Read, len: usize) -> io::Result<T> {
    if !(1..=MAX_CONTROL).contains(&len) {
        return Err(io::Error::other("Invalid display message length"));
    }
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}
pub fn send(w: &mut impl Write, msg: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(msg)?;
    if bytes.len() > MAX_CONTROL {
        return Err(io::Error::other("Display message too large"));
    }
    w.write_all(&(bytes.len() as u32).to_be_bytes())?;
    w.write_all(&bytes)
}
// In either direction the top bits of the length are free for compact
// records. Normal controls (including clipboard text) stay length bounded.
const BINARY: u32 = 1 << 31;
const COMPRESSED: u32 = 1 << 30;
const RECEIPT: u32 = 1 << 29;
// Tag 011 carries two 13-bit coordinates followed by a window ID.
const POINT_BITS: u32 = 13;
const POINT_MASK: u32 = (1 << POINT_BITS) - 1;
pub const SEQ_MASK: u64 = (RECEIPT - 1) as u64;

pub fn send_input(out: &mut impl Write, msg: &Input) -> io::Result<()> {
    let word = match *msg {
        Input::Point(id, x, y) if u32::from(x | y) <= POINT_MASK => {
            let tag = COMPRESSED | RECEIPT | (u32::from(x) << POINT_BITS) | u32::from(y);
            out.write_all(&tag.to_be_bytes())?;
            id
        }
        Input::Key(id, code, down, text) => {
            // A physical key code, state bit and optional Unicode scalar
            // fit alongside the tag. Preserve releases as separate events.
            let ch = text.map_or(0, |c| c as u32 + 1);
            let tag = BINARY | (u32::from(code) << 22) | (u32::from(down) << 21) | ch;
            out.write_all(&tag.to_be_bytes())?;
            id
        }
        Input::Ack(seq) if seq <= SEQ_MASK => COMPRESSED | seq as u32,
        Input::Receipt(seq) if seq <= SEQ_MASK => RECEIPT | seq as u32,
        _ => return send(out, msg),
    };
    out.write_all(&word.to_be_bytes())
}

#[cfg(any(test, target_os = "linux"))]
pub fn read_input(r: &mut impl Read) -> io::Result<Input> {
    let tag = prefix(r)?;
    let seq = u64::from(tag) & SEQ_MASK;
    match tag >> 29 {
        0 => control(r, tag as usize),
        1 => Ok(Input::Receipt(seq)),
        2 => Ok(Input::Ack(seq)),
        3 if seq < 1 << (2 * POINT_BITS) => Ok(Input::Point(
            prefix(r)?,
            (seq >> POINT_BITS) as u16,
            (tag & POINT_MASK) as u16,
        )),
        4 | 5 => {
            let text = match tag & 0x1f_ffff {
                0 => None,
                n => Some(
                    char::from_u32(n - 1).ok_or_else(|| io::Error::other("Invalid display key"))?,
                ),
            };
            Ok(Input::Key(
                prefix(r)?,
                (tag >> 22) as u8,
                tag & (1 << 21) != 0,
                text,
            ))
        }
        _ => Err(io::Error::other("Invalid display input")),
    }
}

#[cfg(any(test, target_os = "linux"))]
pub fn present(out: &mut impl Write, seq: u64) -> io::Result<()> {
    out.write_all(&(COMPRESSED | seq as u32).to_be_bytes())
}

// Keep one bounded compression history per connection. Flush every batch
// immediately so a lone key does not wait for the next update. Never feed
// input, clipboard contents or other control traffic into this dictionary.
const WINDOW_LOG: u32 = 19;
// Half a megabyte holds about four tiles of text. A longer history also
// covers whole windows, so going back to an earlier page, tab or menu
// costs little. Long matches are found separately, at a low fixed cost.
const LONG_WINDOW_LOG: u32 = 23;
#[cfg(any(test, target_os = "linux"))]
pub struct Encoder(zstd::stream::write::Encoder<'static, Vec<u8>>);
#[cfg(any(test, target_os = "linux"))]
impl Encoder {
    pub fn new() -> io::Result<Self> {
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 2)?;
        encoder.window_log(WINDOW_LOG)?;
        Ok(Self(encoder))
    }
    /// Switch to the long history once the viewer is known to accept it.
    pub fn restart(&mut self, out: &mut impl Write) -> io::Result<()> {
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3)?;
        encoder.long_distance_matching(true)?;
        encoder.window_log(LONG_WINDOW_LOG)?;
        self.0 = encoder;
        send(out, &Update::Restart)
    }
    pub fn send_batch(&mut self, out: &mut impl Write, batch: &[u8]) -> io::Result<usize> {
        if !(14..=MAX_BLOCK).contains(&batch.len()) {
            return Err(io::Error::other("Invalid display batch"));
        }
        if batch.len() < 32 {
            out.write_all(&(BINARY | batch.len() as u32).to_be_bytes())?;
            out.write_all(batch)?;
            return Ok(4 + batch.len());
        }
        self.0.get_mut().clear();
        self.0.write_all(batch)?;
        self.0.flush()?;
        let packed = self.0.get_ref();
        let len = packed.len() + 4;
        out.write_all(&(BINARY | COMPRESSED | len as u32).to_be_bytes())?;
        out.write_all(&(batch.len() as u32).to_be_bytes())?;
        out.write_all(packed)?;
        Ok(4 + len)
    }
}

pub struct Decoder(zstd::stream::raw::Decoder<'static>);
impl Decoder {
    pub fn new() -> io::Result<Self> {
        Self::with_window(WINDOW_LOG)
    }
    fn with_window(log: u32) -> io::Result<Self> {
        let mut decoder = zstd::stream::raw::Decoder::new()?;
        decoder.set_parameter(zstd::stream::raw::DParameter::WindowLogMax(log))?;
        Ok(Self(decoder))
    }
    pub fn read_update(&mut self, r: &mut impl Read) -> io::Result<(Update, Vec<u8>)> {
        let tag = prefix(r)?;
        if tag >> 29 == 2 {
            return Ok((Update::Present(u64::from(tag) & SEQ_MASK), Vec::new()));
        }
        if tag & BINARY == 0 {
            let update = control(r, tag as usize)?;
            if let Update::Icon {
                width, height, len, ..
            } = update
                && (width, height, len) != (0, 0, 0)
            {
                if !(1..=ICON_SIZE).contains(&width)
                    || !(1..=ICON_SIZE).contains(&height)
                    || !(1..=20 * 1024).contains(&len)
                {
                    return Err(io::Error::other("Invalid window icon dimensions"));
                }
                let expected = usize::from(width) * usize::from(height) * 4;
                let mut packed = vec![0; len as usize];
                r.read_exact(&mut packed)?;
                let pixels = zstd::bulk::decompress(&packed, expected)?;
                if pixels.len() != expected {
                    return Err(io::Error::other("Incomplete window icon"));
                }
                return Ok((update, pixels));
            }
            if let Update::CursorImage {
                width,
                height,
                x,
                y,
                len,
            } = update
            {
                if !(1..=128).contains(&width)
                    || !(1..=128).contains(&height)
                    || !(1..=80 * 1024).contains(&len)
                {
                    return Err(io::Error::other("Invalid cursor dimensions"));
                }
                let expected = usize::from(width) * usize::from(height) * 4;
                let mut packed = vec![0; len as usize];
                r.read_exact(&mut packed)?;
                let bytes = zstd::bulk::decompress(&packed, expected)?;
                if bytes.len() != expected {
                    return Err(io::Error::other("Incomplete cursor"));
                }
                let (words, _) = bytes.as_chunks::<4>();
                let argb = words.iter().map(|&p| u32::from_le_bytes(p)).collect();
                let cursor = Cursor {
                    width,
                    height,
                    x,
                    y,
                    argb,
                };
                return Ok((Update::Cursor(cursor), Vec::new()));
            }
            if let Update::Restart = update {
                *self = Self::with_window(LONG_WINDOW_LOG)?;
            }
            return Ok((update, Vec::new()));
        }
        let len = (tag & !(BINARY | COMPRESSED)) as usize;
        if !(5..=MAX_BLOCK + 4100).contains(&len) {
            return Err(io::Error::other("Invalid display batch"));
        }
        let data = if tag & COMPRESSED != 0 {
            let raw = prefix(r)?;
            self.decode(r, raw, (len - 4) as u32)?
        } else {
            if !(14..=MAX_BLOCK).contains(&len) {
                return Err(io::Error::other("Invalid raw display batch"));
            }
            let mut bytes = vec![0; len];
            r.read_exact(&mut bytes)?;
            bytes
        };
        Ok((Update::Pixels, data))
    }
}
// Patches in a batch are applied in order. The width is at most 8192,
// leaving two bits in the header to identify the representation.
const COPY_ROWS: u16 = 1 << 15;
const TWO_COLORS: u16 = 1 << 14;
const SOLID: u16 = COPY_ROWS | TWO_COLORS;
// In short strips keep each glyph's columns contiguous across scanlines.
// Retain all three channels for subpixel antialiasing and omit X padding.
const COLUMNS: u16 = 1 << 15;
// The first byte of the data names one of the formats below. Only sent to
// viewers that opted in.
const EXTENDED: u16 = 1 << 14;
const HEIGHT_FLAGS: u16 = COLUMNS | EXTENDED;
const RGB: u8 = 0;
const PREDICTED: u8 = 1;
const JPEG: u8 = 2;
const HOLD: u8 = 3;
#[cfg(any(test, target_os = "linux"))]
fn header(batch: &mut Vec<u8>, id: u32, a: Area, flags: u16) {
    batch.extend_from_slice(&id.to_be_bytes());
    for v in [a.x, a.y, a.w | flags, a.h] {
        batch.extend_from_slice(&v.to_be_bytes());
    }
}
#[cfg(any(test, target_os = "linux"))]
pub fn append(batch: &mut Vec<u8>, id: u32, a: Area, pixels: &[u8], extended: bool) {
    debug_assert_eq!(pixels.len(), a.bytes());
    // Whitespace between lines often repeats the same scanline, even
    // with a border or multiple background colors. Isolate those runs
    // so the text between them can use the existing short-strip codec.
    if a.h > 32 && a.w >= 16 {
        let stride = usize::from(a.w) * 4;
        let row = |y: u16| usize::from(y) * stride;
        let mut cuts = Vec::new();
        let mut y = 0;
        while y + 2 < a.h {
            let line = &pixels[row(y)..row(y + 1)];
            let mut end = y + 1;
            while end < a.h && line == &pixels[row(end)..row(end + 1)] {
                end += 1;
            }
            if end - y >= 3 {
                if y > 0 && cuts.last() != Some(&y) {
                    cuts.push(y);
                }
                if end < a.h {
                    cuts.push(end);
                }
                // Avoid fragmenting striped graphics into tiny patches.
                if cuts.len() >= 16 {
                    return append_patch(batch, id, a, pixels, extended);
                }
            }
            y = end;
        }
        let mut top = 0;
        for end in cuts.into_iter().chain([a.h]) {
            let strip = Area {
                y: a.y + top,
                h: end - top,
                ..a
            };
            append_patch(batch, id, strip, &pixels[row(top)..row(end)], extended);
            top = end;
        }
        return;
    }
    append_patch(batch, id, a, pixels, extended);
}
#[cfg(any(test, target_os = "linux"))]
fn append_patch(batch: &mut Vec<u8>, id: u32, a: Area, pixels: &[u8], extended: bool) {
    // Grayscale/antialiased glyphs and images fall back as soon as a
    // third color is encountered. Store a bit per pixel for two-color UI.
    let (words, _) = pixels.as_chunks::<4>();
    let first = words[0];
    let Some(&second) = words.iter().find(|&&p| p != first) else {
        header(batch, id, a, SOLID);
        batch.extend_from_slice(&first[..3]);
        return;
    };
    if words.iter().all(|&p| p == first || p == second) {
        header(batch, id, a, TWO_COLORS);
        batch.extend_from_slice(&first[..3]);
        batch.extend_from_slice(&second[..3]);
        for group in words.chunks(8) {
            let mut bits = 0;
            for (i, p) in group.iter().enumerate() {
                bits |= u8::from(*p == second) << i;
            }
            batch.push(bits);
        }
        return;
    }
    if a.h <= 32 {
        header(
            batch,
            id,
            Area {
                h: a.h | COLUMNS,
                ..a
            },
            0,
        );
        batch.reserve(words.len() * 3);
        for x in 0..usize::from(a.w) {
            for p in words[x..].iter().step_by(usize::from(a.w)) {
                batch.extend_from_slice(&p[..3]);
            }
        }
    } else if extended {
        extended_header(batch, id, a);
        if codec::photographic(pixels) {
            batch.push(PREDICTED);
            codec::residuals(pixels, a.w.into(), batch);
        } else {
            batch.push(RGB);
            batch.reserve(words.len() * 3);
            for p in words {
                batch.extend_from_slice(&p[..3]);
            }
        }
    } else {
        header(batch, id, a, 0);
        batch.extend_from_slice(pixels);
    }
}
#[cfg(any(test, target_os = "linux"))]
fn extended_header(batch: &mut Vec<u8>, id: u32, a: Area) {
    let h = a.h | EXTENDED;
    header(batch, id, Area { h, ..a }, 0);
}
/// The next `Present` comes in the middle of a repaint of this window. Keep
/// showing its last complete picture.
#[cfg(any(test, target_os = "linux"))]
pub fn hold(batch: &mut Vec<u8>, id: u32) {
    let (x, y, w, h) = (0, 0, 1, 1);
    extended_header(batch, id, Area { x, y, w, h });
    // Padded to the smallest batch.
    batch.extend_from_slice(&[HOLD, 0]);
}

/// An approximation to be replaced by exact pixels later.
#[cfg(any(test, target_os = "linux"))]
pub fn preview(batch: &mut Vec<u8>, id: u32, a: Area, data: &[u8]) {
    extended_header(batch, id, a);
    batch.push(JPEG);
    batch.extend_from_slice(&(data.len() as u32).to_be_bytes());
    batch.extend_from_slice(data);
}
#[cfg(any(test, target_os = "linux"))]
pub fn copy_rows(batch: &mut Vec<u8>, id: u32, a: Area, source_y: u16) {
    header(batch, id, a, COPY_ROWS);
    batch.extend_from_slice(&source_y.to_be_bytes());
}

#[derive(Debug, PartialEq, Eq)]
pub enum Patch<'a> {
    Pixels(&'a [u8]),
    Columns(&'a [u8]),
    // Packed BGR rows.
    Rgb(&'a [u8]),
    Predicted(&'a [u8]),
    Jpeg(&'a [u8]),
    Rows(u16),
    Fill(u32),
    Mask([u32; 2], &'a [u8]),
    // Changes no pixels. The window's repaint is incomplete.
    Hold,
}
impl Patch<'_> {
    /// Decode a format that takes real work to the rows of an Rgb patch.
    pub fn expand(&self, a: Area) -> Option<io::Result<Vec<u8>>> {
        match self {
            Self::Predicted(data) => Some(codec::restore(data, a)),
            Self::Jpeg(data) => Some(codec::unjpeg(data, a)),
            _ => None,
        }
    }

    pub fn apply(self, a: Area, w: u16, h: u16, pixels: &mut [u32]) -> io::Result<()> {
        let invalid = || io::Error::other("Pixel block outside window");
        let stride = usize::from(w);
        if !a.fits(w, h) || pixels.len() != stride * usize::from(h) {
            return Err(invalid());
        }
        let width = usize::from(a.w);
        let start = |y: u16| usize::from(y) * stride + usize::from(a.x);
        match self {
            Self::Hold => {}
            Self::Fill(color) => {
                for dy in 0..a.h {
                    let i = start(a.y + dy);
                    pixels[i..i + width].fill(color);
                }
            }
            Self::Mask(colors, bits) => {
                if bits.len() != (a.bytes() / 4).div_ceil(8) {
                    return Err(invalid());
                }
                let mut bit = 0;
                for dy in 0..a.h {
                    let i = start(a.y + dy);
                    for pixel in &mut pixels[i..i + width] {
                        *pixel = colors[((bits[bit / 8] >> (bit % 8)) & 1) as usize];
                        bit += 1;
                    }
                }
            }
            Self::Columns(columns) => {
                if columns.len() != a.bytes() / 4 * 3 {
                    return Err(invalid());
                }
                for (x, column) in columns.chunks_exact(usize::from(a.h) * 3).enumerate() {
                    let mut i = start(a.y) + x;
                    for &[b, g, r] in column.as_chunks::<3>().0 {
                        pixels[i] = u32::from_le_bytes([b, g, r, 0]);
                        i += stride;
                    }
                }
            }
            Self::Predicted(_) | Self::Jpeg(_) => {
                let rows = self.expand(a).unwrap()?;
                Patch::Rgb(&rows).apply(a, w, h, pixels)?;
            }
            Self::Rgb(bytes) => {
                if bytes.len() != a.bytes() / 4 * 3 {
                    return Err(invalid());
                }
                for (dy, line) in bytes.chunks_exact(width * 3).enumerate() {
                    let offset = start(a.y) + dy * stride;
                    for (dst, &[b, g, r]) in
                        pixels[offset..].iter_mut().zip(line.as_chunks::<3>().0)
                    {
                        *dst = u32::from_le_bytes([b, g, r, 0]);
                    }
                }
            }
            Self::Pixels(bytes) => {
                if bytes.len() != a.bytes() {
                    return Err(invalid());
                }
                for (dy, line) in bytes.chunks_exact(width * 4).enumerate() {
                    let offset = start(a.y) + dy * stride;
                    for (dst, src) in pixels[offset..].iter_mut().zip(line.as_chunks::<4>().0) {
                        *dst = u32::from_le_bytes([src[0], src[1], src[2], 0]);
                    }
                }
            }
            Self::Rows(y) => {
                if !(Area { y, ..a }).fits(w, h) {
                    return Err(invalid());
                }
                if width == stride {
                    let src = start(y);
                    pixels.copy_within(src..src + width * usize::from(a.h), start(a.y));
                    return Ok(());
                }
                // Like memmove, read the trailing rows first when moving down.
                for i in 0..a.h {
                    let dy = if y < a.y { a.h - 1 - i } else { i };
                    let src = start(y + dy);
                    pixels.copy_within(src..src + width, start(a.y + dy));
                }
            }
        }
        Ok(())
    }
}
pub fn take<'a>(batch: &mut &'a [u8]) -> io::Result<(u32, Area, Patch<'a>)> {
    let bad = || io::Error::other("Invalid display rectangle");
    let (header, tail) = batch.split_at_checked(12).ok_or_else(bad)?;
    let id = u32::from_be_bytes(header[..4].try_into().unwrap());
    let word = |i: usize| u16::from_be_bytes([header[i], header[i + 1]]);
    let area = Area {
        x: word(4),
        y: word(6),
        w: word(8) & !SOLID,
        h: word(10) & !HEIGHT_FLAGS,
    };
    if !area.fits(MAX_DIM, MAX_DIM) {
        return Err(bad());
    }
    let kind = word(8) & SOLID;
    let columns = word(10) & COLUMNS != 0;
    let extended = word(10) & EXTENDED != 0;
    if (columns || extended) && (kind != 0 || columns == extended) {
        return Err(bad());
    }
    if extended {
        let (&format, tail) = tail.split_first().ok_or_else(bad)?;
        let (size, tail) = if format == JPEG {
            let (len, tail) = tail.split_first_chunk().ok_or_else(bad)?;
            (u32::from_be_bytes(*len) as usize, tail)
        } else if format == HOLD {
            (1, tail)
        } else {
            (area.bytes() / 4 * 3, tail)
        };
        let (p, next) = tail.split_at_checked(size).ok_or_else(bad)?;
        *batch = next;
        let patch = match format {
            RGB => Patch::Rgb(p),
            PREDICTED => Patch::Predicted(p),
            JPEG => Patch::Jpeg(p),
            HOLD => Patch::Hold,
            _ => return Err(bad()),
        };
        return Ok((id, area, patch));
    }
    let size = match kind {
        COPY_ROWS => 2,
        SOLID => 3,
        TWO_COLORS => 6 + (area.bytes() / 4).div_ceil(8),
        _ if columns => area.bytes() / 4 * 3,
        _ => area.bytes(),
    };
    let (p, next) = tail.split_at_checked(size).ok_or_else(bad)?;
    *batch = next;
    let color = |i: usize| u32::from_le_bytes([p[i], p[i + 1], p[i + 2], 0]);
    let patch = match kind {
        COPY_ROWS => Patch::Rows(u16::from_be_bytes([p[0], p[1]])),
        SOLID => Patch::Fill(color(0)),
        TWO_COLORS => Patch::Mask([color(0), color(3)], &p[6..]),
        _ if columns => Patch::Columns(p),
        _ => Patch::Pixels(p),
    };
    Ok((id, area, patch))
}
impl Decoder {
    pub(super) fn decode(&mut self, r: &mut impl Read, raw: u32, len: u32) -> io::Result<Vec<u8>> {
        use zstd::stream::raw::Operation;
        if !(14..=MAX_BLOCK).contains(&(raw as usize)) || len as usize > MAX_BLOCK + 4096 {
            return Err(io::Error::other("Invalid pixel block"));
        }
        let mut bytes = vec![0; len as usize];
        r.read_exact(&mut bytes)?;
        // One extra byte detects excess output even if zstd consumed all input.
        let mut data = vec![0; raw as usize + 1];
        let status = self.0.run_on_buffers(&bytes, &mut data)?;
        if status.bytes_read != bytes.len() || status.bytes_written != raw as usize {
            return Err(io::Error::other("Incorrect pixel block size"));
        }
        data.pop();
        Ok(data)
    }
}
