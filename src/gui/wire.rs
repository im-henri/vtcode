//! Length-delimited controls and binary display patches. Never trust a
//! peer-supplied size for an allocation or a slice.
use super::*;
use serde::de::DeserializeOwned;
pub const MAX_DIM: u16 = 8192;
pub const MAX_PIXELS: usize = 32 * 1024 * 1024;
pub const MAX_CLIP: usize = 1024 * 1024;
pub const MAX_BLOCK: usize = 1024 * 1024;
const MAX_CONTROL: usize = MAX_CLIP * 6 + 64;
const VERSION: u8 = 3;
#[derive(Serialize, Deserialize)]
pub struct Hello {
    version: u8,
    error: Option<String>,
}
impl Hello {
    pub fn new(error: Option<String>) -> Self {
        Self {
            version: VERSION,
            error,
        }
    }
    pub fn check(self) -> io::Result<()> {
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
    #[serde(skip)]
    Pixels,
    Present(u64),
    Clipboard(String),
    Cursor {
        width: u16,
        height: u16,
        x: u16,
        y: u16,
        argb: Vec<u32>,
    },
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Input {
    Ack(u64),
    Focus(u32, bool),
    Resize(u32, u16, u16),
    Move(u32, i32, i32),
    Close(u32),
    Point(u32, u16, u16),
    Button(u32, u16, u16, u8, bool),
    Wheel(u32, u16, u16, u8, u8),
    Key(u32, u8, bool, Option<char>),
    Clipboard(String),
    ShareClipboard,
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
// The high bits of the length distinguish pixel packets from JSON controls.
// Small updates often cost less than the Zstd frame and decoded length.
const BINARY: u32 = 1 << 31;
const COMPRESSED: u32 = 1 << 30;
#[cfg(any(test, target_os = "linux"))]
pub fn send_batch(
    out: &mut impl Write,
    encoder: &mut zstd::bulk::Compressor<'_>,
    batch: &[u8],
) -> io::Result<usize> {
    if !(14..=MAX_BLOCK).contains(&batch.len()) {
        return Err(io::Error::other("Invalid display batch"));
    }
    if batch.len() >= 96 {
        let packed = encoder.compress(batch)?;
        if packed.len() + 4 < batch.len() {
            let len = packed.len() + 4;
            out.write_all(&(BINARY | COMPRESSED | len as u32).to_be_bytes())?;
            out.write_all(&(batch.len() as u32).to_be_bytes())?;
            out.write_all(&packed)?;
            return Ok(4 + len);
        }
    }
    out.write_all(&(BINARY | batch.len() as u32).to_be_bytes())?;
    out.write_all(batch)?;
    Ok(4 + batch.len())
}
pub fn read_update(r: &mut impl Read) -> io::Result<(Update, Vec<u8>)> {
    let tag = prefix(r)?;
    if tag & BINARY == 0 {
        return Ok((control(r, tag as usize)?, Vec::new()));
    }
    let len = (tag & !(BINARY | COMPRESSED)) as usize;
    if !(5..=MAX_BLOCK).contains(&len) {
        return Err(io::Error::other("Invalid display batch"));
    }
    let data = if tag & COMPRESSED != 0 {
        let raw = prefix(r)?;
        decode(r, raw, (len - 4) as u32)?
    } else {
        let mut bytes = vec![0; len];
        r.read_exact(&mut bytes)?;
        bytes
    };
    Ok((Update::Pixels, data))
}
// Patches in a batch are applied in order. The width is at most 8192,
// leaving two bits in the header to identify the representation.
const COPY_ROWS: u16 = 1 << 15;
const TWO_COLORS: u16 = 1 << 14;
const SOLID: u16 = COPY_ROWS | TWO_COLORS;
#[cfg(any(test, target_os = "linux"))]
fn header(batch: &mut Vec<u8>, id: u32, a: Area, flags: u16) {
    batch.extend_from_slice(&id.to_be_bytes());
    for v in [a.x, a.y, a.w | flags, a.h] {
        batch.extend_from_slice(&v.to_be_bytes());
    }
}
#[cfg(any(test, target_os = "linux"))]
pub fn append(batch: &mut Vec<u8>, id: u32, a: Area, pixels: &[u8]) {
    debug_assert_eq!(pixels.len(), a.bytes());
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
    header(batch, id, a, 0);
    batch.extend_from_slice(pixels);
}
#[cfg(any(test, target_os = "linux"))]
pub fn copy_rows(batch: &mut Vec<u8>, id: u32, a: Area, source_y: u16) {
    header(batch, id, a, COPY_ROWS);
    batch.extend_from_slice(&source_y.to_be_bytes());
}

#[derive(Debug, PartialEq, Eq)]
pub enum Patch<'a> {
    Pixels(&'a [u8]),
    Rows(u16),
    Fill(u32),
    Mask([u32; 2], &'a [u8]),
}
impl Patch<'_> {
    pub fn apply(self, a: Area, w: u16, h: u16, pixels: &mut [u32]) -> io::Result<()> {
        let invalid = || io::Error::other("Pixel block outside window");
        let stride = usize::from(w);
        if !a.fits(w, h) || pixels.len() != stride * usize::from(h) {
            return Err(invalid());
        }
        let width = usize::from(a.w);
        let start = |y: u16| usize::from(y) * stride + usize::from(a.x);
        match self {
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
        h: word(10),
    };
    if !area.fits(MAX_DIM, MAX_DIM) {
        return Err(bad());
    }
    let kind = word(8) & SOLID;
    let size = match kind {
        COPY_ROWS => 2,
        SOLID => 3,
        TWO_COLORS => 6 + (area.bytes() / 4).div_ceil(8),
        _ => area.bytes(),
    };
    let (p, next) = tail.split_at_checked(size).ok_or_else(bad)?;
    *batch = next;
    let color = |i: usize| u32::from_le_bytes([p[i], p[i + 1], p[i + 2], 0]);
    let patch = match kind {
        COPY_ROWS => Patch::Rows(u16::from_be_bytes([p[0], p[1]])),
        SOLID => Patch::Fill(color(0)),
        TWO_COLORS => Patch::Mask([color(0), color(3)], &p[6..]),
        _ => Patch::Pixels(p),
    };
    Ok((id, area, patch))
}
pub fn decode(r: &mut impl Read, raw: u32, len: u32) -> io::Result<Vec<u8>> {
    if !(14..=MAX_BLOCK).contains(&(raw as usize)) || len as usize > MAX_BLOCK + 4096 {
        return Err(io::Error::other("Invalid pixel block"));
    }
    let mut bytes = vec![0; len as usize];
    r.read_exact(&mut bytes)?;
    let data = zstd::bulk::decompress(&bytes, raw as usize)?;
    if data.len() != raw as usize {
        return Err(io::Error::other("Short pixel block"));
    }
    Ok(data)
}
