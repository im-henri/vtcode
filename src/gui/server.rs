//! A compositing manager for the private X display. X11 replies stay on the
//! compute node. Dirty tiles accumulate locally while the viewer is behind.
use super::{
    display, flow,
    wire::{self, Area, Input, Update, Window, codec},
    *,
};
use anyhow::Result;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    ops::Range,
    os::{
        fd::AsRawFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    time::Instant,
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    cookie::Cookie,
    protocol::{
        Event,
        composite::{ConnectionExt as _, Redirect},
        damage::{ConnectionExt as _, ReportLevel},
        shm::{self, ConnectionExt as _},
        xfixes::{ConnectionExt as _, CursorNotifyMask, SelectionEventMask},
        xproto::{self as x, ConnectionExt as _},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection as X,
    wrapper::ConnectionExt as _,
};

#[path = "server_icons.rs"]
mod icons;

pub(super) fn run(key: &str) -> io::Result<()> {
    let mut output = io::BufWriter::new(io::stdout());
    let start = || -> Result<_> {
        let (conn, lock) = display::connect(key)?;
        let wm = Desktop::new(conn)?;
        Ok((wm, lock))
    };
    let (mut wm, _lock) = match start() {
        Ok(pair) => pair,
        Err(e) => {
            wire::send(&mut output, &wire::Hello::new(Some(e.to_string())))?;
            return output.flush();
        }
    };
    wire::send(&mut output, &wire::Hello::new(None))?;
    output.flush()?;
    let (tx, rx) = mpsc::sync_channel(256);
    let (wake, mut notify) = UnixStream::pair()?;
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        while let Ok(event) = wire::read_input(&mut stdin) {
            if tx.send(event).is_err() || notify.write_all(&[1]).is_err() {
                break;
            }
        }
    });
    wm.serve(&mut output, rx, wake).map_err(describe)
}

// Wait for X damage or complete input messages. The stdin reader can be
// blocked halfway through a clipboard transfer without stalling repaints.
fn wait(c: &X, wake: &mut UnixStream, timeout: Duration) -> io::Result<()> {
    let mut fds = [c.stream().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let ms = timeout.as_micros().div_ceil(1000).min(100) as i32;
    // SAFETY: both borrowed fds and both pollfd entries live across poll.
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms) } < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    } else if fds[1].revents & libc::POLLIN != 0 {
        // The channel holds the actual messages. Any number of wakeups
        // (including EOF) is sufficient to check it again.
        let _ = wake.read(&mut [0; 256])?;
    }
    Ok(())
}

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS, WM_DELETE_WINDOW, WM_NAME, WM_TRANSIENT_FOR, WM_STATE,
        UTF8_STRING, _NET_WM_NAME, _NET_WM_ICON, _NET_ACTIVE_WINDOW, _NET_SUPPORTED,
        CLIPBOARD, TARGETS, VTCODE_CLIPBOARD, WM_CHANGE_STATE, _NET_SUPPORTING_WM_CHECK,
        _NET_WM_MOVERESIZE, _NET_WM_STATE, _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_MAXIMIZED_HORZ, _NET_WM_STATE_MAXIMIZED_VERT,
        _XSETTINGS_S0, _XSETTINGS_SETTINGS, MANAGER,
    }
}

// The XSETTINGS property with only the font DPI, in 1/1024ths.
fn xsettings(serial: u32, dpi: u16) -> Vec<u8> {
    let name = b"Xft/DPI";
    let mut out = vec![0; 4]; // LSBFirst
    out.extend(serial.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out.extend([0, 0]); // An integer.
    out.extend((name.len() as u16).to_le_bytes());
    out.extend(name);
    out.resize(out.len().next_multiple_of(4), 0);
    out.extend(serial.to_le_bytes());
    out.extend((i32::from(dpi) * 1024).to_le_bytes());
    out
}

// Fewer X requests across a row without reducing the vertical range of
// the scroll search. Limit small repaints to their damaged scanlines.
const TILE_WIDTH: u16 = 256;
const TILE_HEIGHT: u16 = 128;
const PIPELINE: usize = 8;
const SLOT: usize = TILE_WIDTH as usize * TILE_HEIGHT as usize * 4;

// How long a photo stays unchanged before its exact pixels are sent.
const SETTLE: Duration = Duration::from_millis(150);
// A better preview to send when exact pixels would take too long.
const FINE_QUALITY: u8 = 90;
// Typical compressed size of a photo per pixel, without loss.
const EXACT_BYTES: f64 = 1.3;

// Show a repaint in pieces if it takes longer than this to send.
const PATIENCE: Duration = Duration::from_millis(200);

// Apps may draw a window with several requests. After a change larger than a
// typed character, wait until nothing is drawn for a moment, but not forever.
const QUIET: Duration = Duration::from_micros(1500);
const DRAWING: Duration = Duration::from_millis(8);

// The best preview that can arrive without a noticeable delay, or None if
// there is time for exact pixels.
fn preview_quality(flow: &flow::Flow, pixels: usize) -> Option<u8> {
    let pixels = pixels as f64;
    if flow.seconds(pixels * EXACT_BYTES) < 0.08 {
        return None;
    }
    let fits = |&&(_, bytes): &&(u8, f64)| flow.seconds(pixels * bytes) < 0.12;
    let choices = [(85, 0.16), (70, 0.1), (50, 0.08)];
    Some(
        choices
            .iter()
            .find(fits)
            .map_or(35, |(quality, _)| *quality),
    )
}

// Coalesce verified copies before compression. Adjacent columns are
// independent. Adjacent rows can only become one memmove if the first
// operation did not overwrite the source of the second.
#[derive(Clone, Copy)]
struct ScrollCopy {
    id: u32,
    area: Area,
    source: u16,
}

impl ScrollCopy {
    fn join(&mut self, next: Self) -> bool {
        let a = &mut self.area;
        let b = next.area;
        // The decoder bounds the expanded area even for a 14-byte copy.
        if self.id != next.id
            || self.source + b.y != next.source + a.y
            || a.bytes() + b.bytes() > wire::MAX_BLOCK
        {
            return false;
        }
        if a.y == b.y && a.h == b.h && a.x + a.w == b.x {
            a.w += b.w;
        } else if a.x == b.x && a.w == b.w && a.y + a.h == b.y && self.source > a.y {
            a.h += b.h;
        } else if a.x == b.x && a.w == b.w && b.y + b.h == a.y && self.source < a.y {
            a.y = b.y;
            a.h += b.h;
            self.source = next.source;
        } else {
            return false;
        }
        true
    }
}

#[derive(Default)]
struct Batch {
    bytes: Vec<u8>,
    copies: Vec<ScrollCopy>,
}

impl Batch {
    fn copy_rows(&mut self, id: u32, area: Area, source: u16) {
        let mut next = ScrollCopy { id, area, source };
        // Completing a horizontal span can also complete a vertical span.
        while let Some(last) = self.copies.last_mut() {
            if !last.join(next) {
                break;
            }
            next = self.copies.pop().unwrap();
        }
        self.copies.push(next);
    }

    fn len(&self) -> usize {
        self.bytes.len() + self.copies.len() * 14
    }

    fn bytes(&mut self) -> &mut Vec<u8> {
        // A pixel patch may overwrite a source, so never move it past a copy.
        for copy in self.copies.drain(..) {
            wire::copy_rows(&mut self.bytes, copy.id, copy.area, copy.source);
        }
        &mut self.bytes
    }
}

// Xvfb can write a tile directly into a private, fd-backed segment. Read
// the slot only after its reply, and keep the ordinary GetImage fallback
// for displays without MIT-SHM 1.2. The X connection owns the segment.
struct SharedImages {
    id: shm::Seg,
    file: File,
}
enum Capture<'a> {
    Shared(Cookie<'a, X, shm::GetImageReply>, &'a File, u32),
    Inline(Cookie<'a, X, x::GetImageReply>),
}
impl SharedImages {
    fn new(c: &X) -> Result<Self> {
        let version = c.shm_query_version()?.reply()?;
        anyhow::ensure!((version.major_version, version.minor_version) >= (1, 2));
        let id = c.generate_id()?;
        let segment = c
            .shm_create_segment(id, (PIPELINE * SLOT) as u32, false)?
            .reply()?;
        Ok(Self {
            id,
            file: File::from(segment.shm_fd),
        })
    }
}
// Row and column of a tile.
type Tile = (u16, u16);

struct Dirty {
    lines: Range<u16>,
    // The repaint that first touched the tile. New damage keeps it, so that
    // continuous motion at the top cannot starve the bottom.
    since: u64,
}

// Rows the viewer only has an approximation of, one bit each.
struct Lossy {
    rows: u128,
    quality: u8,
    due: Instant,
}

// Detailed pixels that keep changing, such as a video.
struct Motion {
    count: u8,
    last: Instant,
}

// How to encode one frame.
struct Pace {
    // Formats only a recent viewer understands, including previews.
    extended: bool,
    // Set when exact photos would take noticeably long to arrive.
    quality: Option<u8>,
    limit: usize,
}

impl Pace {
    // Whether sending this many pixels would noticeably delay a keystroke.
    fn slow(flow: &flow::Flow, pixels: usize) -> bool {
        flow.seconds(pixels as f64 * 0.1) > 0.03
    }
}

// Previews at this quality are hard to tell from the original in motion.
const MOTION_QUALITY: u8 = 85;

struct Surface {
    info: Window,
    pixmap: u32,
    damage: u32,
    // The window as it was when the current repaint began. Apps keep drawing
    // while it is sent, and the viewer must not mix two of their frames.
    snapshot: u32,
    gc: u32,
    // Nothing was copied to the snapshot yet.
    blank: bool,
    visible: bool,
    // Damage was reported that is not part of a repaint yet.
    stale: bool,
    // What the repaint being copied covers. Set while the app may still be
    // drawing it: when that began, and when to look again.
    region: u32,
    drawing: Option<(Instant, Instant)>,
    // Damage was reported since the last copy.
    drawn: bool,
    // What is left to send of the current repaint, and when it began.
    dirty: BTreeMap<Tile, Dirty>,
    began: Instant,
    // Dirty tiles in the order to send them. Rebuilt after new damage.
    order: VecDeque<Tile>,
    // How many tiles at the front are small changes away from any others,
    // such as a typed character beside a video.
    separate: usize,
    // The viewer has some, but not all, of the remaining tiles.
    partial: bool,
    // The last frame told the viewer to keep showing the previous repaint.
    held: bool,
    planned: bool,
    repaint: u64,
    // The newest pixels sent for each tile, before any loss.
    previous: BTreeMap<Tile, Vec<u8>>,
    lossy: BTreeMap<Tile, Lossy>,
    motion: BTreeMap<Tile, Motion>,
    // Recycle the displaced tile for the next shared-memory read.
    spare: Vec<u8>,
    // Source y minus destination y in each column, used only to propose
    // matches and to read from the leading edge of a scroll first.
    scroll: BTreeMap<u16, i16>,
}

// Track the largest gap between edits while narrowing a repaint. Two small
// changes can otherwise include a whole panel of unchanged text or graphics.
fn changes(tile: Area, before: &[u8], after: &[u8]) -> Option<(Area, u16)> {
    let width = usize::from(tile.w);
    let stride = width * 4;
    let (mut left, mut top, mut right, mut bottom) = (width, usize::from(tile.h), 0, 0);
    let (mut gap, mut split) = (0, 0);
    for (row, (old, new)) in before
        .chunks_exact(stride)
        .zip(after.chunks_exact(stride))
        .enumerate()
    {
        if old == new {
            continue;
        }
        if bottom > 0 && row - bottom > gap {
            gap = row - bottom;
            split = row;
        }
        top = top.min(row);
        bottom = row + 1;
        let (old, new) = (old.as_chunks::<4>().0, new.as_chunks::<4>().0);
        if left != 0
            && let Some(x) = old[..left].iter().zip(new).position(|(a, b)| a != b)
        {
            left = x;
        }
        if right != width
            && let Some(x) = old[right..]
                .iter()
                .zip(&new[right..])
                .rposition(|(a, b)| a != b)
        {
            right += x + 1;
        }
    }
    if right == 0 {
        return None;
    }
    let bounds = Area {
        x: tile.x + left as u16,
        y: tile.y + top as u16,
        w: (right - left) as u16,
        h: (bottom - top) as u16,
    };
    // Charge for an extra patch header and another codec decision. Keep
    // ordinary inter-line whitespace together and split at most once.
    let split = if gap >= 6 && gap * 4 >= bottom - top && gap * (right - left) >= 256 {
        split as u16
    } else {
        0
    };
    Some((bounds, split))
}

fn changed_parts(tile: Area, before: &[u8], after: &[u8], parts: &mut Vec<Area>) -> Option<Area> {
    let (bounds, split) = changes(tile, before, after)?;
    if split == 0 {
        parts.push(bounds);
        return Some(bounds);
    }
    let offset = usize::from(split) * usize::from(tile.w) * 4;
    let top = Area { h: split, ..tile };
    let bottom = Area {
        y: tile.y + split,
        h: tile.h - split,
        ..tile
    };
    // Each side can have completely different horizontal limits.
    for (area, old, new) in [
        (top, &before[..offset], &after[..offset]),
        (bottom, &before[offset..], &after[offset..]),
    ] {
        if let Some((part, _)) = changes(area, old, new) {
            parts.push(part);
        }
    }
    Some(bounds)
}

fn crop(tile: Area, area: Area, pixels: &[u8]) -> Cow<'_, [u8]> {
    let stride = usize::from(tile.w) * 4;
    let left = usize::from(area.x - tile.x) * 4;
    let top = usize::from(area.y - tile.y);
    if area.w == tile.w || area.h == 1 {
        let start = top * stride + left;
        return Cow::Borrowed(&pixels[start..start + area.bytes()]);
    }
    let mut data = Vec::with_capacity(area.bytes());
    for row in top..top + usize::from(area.h) {
        let start = row * stride + left;
        data.extend_from_slice(&pixels[start..start + usize::from(area.w) * 4]);
    }
    Cow::Owned(data)
}
impl Surface {
    fn area(&self, (row, col): Tile) -> Area {
        let (x, y) = (col * TILE_WIDTH, row * TILE_HEIGHT);
        Area {
            x,
            y,
            w: TILE_WIDTH.min(self.info.w - x),
            h: TILE_HEIGHT.min(self.info.h - y),
        }
    }

    fn overdue(&self, now: Instant) -> bool {
        now - self.began > PATIENCE
    }

    // Whether the viewer would show a mix of two frames right now.
    fn incomplete(&self, now: Instant) -> bool {
        self.partial && !self.dirty.is_empty() && !self.overdue(now)
    }

    fn request<'a>(
        &self,
        c: &'a X,
        shared: Option<&'a SharedImages>,
        slot: usize,
        area: Area,
    ) -> Result<Capture<'a>> {
        let (x, y) = (area.x as i16, area.y as i16);
        let format = x::ImageFormat::Z_PIXMAP;
        let Some(shm) = shared else {
            return Ok(Capture::Inline(c.get_image(
                format,
                self.snapshot,
                x,
                y,
                area.w,
                area.h,
                u32::MAX,
            )?));
        };
        let offset = (slot * SLOT) as u32;
        let cookie = c.shm_get_image(
            self.snapshot,
            x,
            y,
            area.w,
            area.h,
            u32::MAX,
            format.into(),
            shm.id,
            offset,
        )?;
        Ok(Capture::Shared(cookie, &shm.file, offset))
    }

    // None if the window was unmapped or resized during the capture.
    fn receive(&mut self, request: Capture<'_>, area: Area) -> Result<Option<Vec<u8>>> {
        let reply = match request {
            Capture::Shared(cookie, file, offset) => match cookie.reply() {
                Ok(image) if image.size as usize == area.bytes() => {
                    let mut pixels = std::mem::take(&mut self.spare);
                    pixels.resize(area.bytes(), 0);
                    file.read_exact_at(&mut pixels, offset.into())?;
                    Ok(pixels)
                }
                Ok(_) => return Ok(None),
                Err(error) => Err(error),
            },
            Capture::Inline(cookie) => cookie.reply().map(|reply| reply.data),
        };
        match reply {
            Ok(pixels) if pixels.len() == area.bytes() => Ok(Some(pixels)),
            Ok(_) | Err(x11rb::errors::ReplyError::X11Error(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    // Decide the order of this repaint. A row copy needs its source intact
    // in the viewer, so find out which way each column moves beforehand.
    fn plan(&mut self, c: &X, shared: Option<&SharedImages>) -> Result<()> {
        if self.planned {
            return Ok(());
        }
        self.planned = true;
        let mut columns: BTreeMap<u16, Vec<u16>> = BTreeMap::new();
        for (tile, dirty) in &self.dirty {
            if dirty.lines.len() > 32 && self.previous.contains_key(tile) {
                columns.entry(tile.1).or_default().push(tile.0);
            }
        }
        self.scroll.retain(|col, _| columns.contains_key(col));
        // One tile in the middle tells. Smaller repaints find their own
        // motion, and their order matters little.
        let probes: Vec<Tile> = columns
            .iter()
            .filter(|(_, rows)| rows.len() >= 2)
            .map(|(&col, rows)| (rows[rows.len() / 2], col))
            .collect();
        for probes in probes.chunks(PIPELINE) {
            let mut requests = Vec::with_capacity(probes.len());
            for (slot, &tile) in probes.iter().enumerate() {
                let area = self.area(tile);
                requests.push((tile, area, self.request(c, shared, slot, area)?));
            }
            for (tile, area, request) in requests {
                let Some(pixels) = self.receive(request, area)? else {
                    continue;
                };
                let shift = self.column_motion(tile, area, &pixels);
                self.scroll.insert(tile.1, shift);
                self.spare = pixels;
            }
        }
        // Send small changes first. They are usually the response to input.
        // The edge of a larger change belongs to it.
        let shift = |col: u16| self.scroll.get(&col).copied().unwrap_or(0);
        let large = |row: u16, col: u16| {
            let tile = self.dirty.get(&(row, col));
            tile.is_some_and(|dirty| dirty.lines.len() > 32 || shift(col) != 0)
        };
        let mut order: Vec<_> = self
            .dirty
            .iter()
            .map(|(&(row, col), dirty)| {
                let place = if shift(col) < 0 { u16::MAX - row } else { row };
                let joined = (row.saturating_sub(1)..=row + 1)
                    .any(|r| (col.saturating_sub(1)..=col + 1).any(|c| large(r, c)));
                ((joined, dirty.since, place, col), (row, col))
            })
            .collect();
        order.sort_unstable_by_key(|(key, _)| *key);
        self.separate = order.iter().filter(|(key, _)| !key.0).count();
        self.order = order.into_iter().map(|(_, tile)| tile).collect();
        self.repaint += 1;
        Ok(())
    }

    // How far the content of this tile moved, or 0. The old position can be
    // anywhere in the column, for example after turning a page by half.
    fn column_motion(&self, tile: Tile, area: Area, pixels: &[u8]) -> i16 {
        let Some(old) = self.previous.get(&tile) else {
            return 0;
        };
        let Some((changed, _)) = changes(area, old, pixels) else {
            return self.scroll.get(&tile.1).copied().unwrap_or(0);
        };
        let verify = |guess: i16| {
            let (shift, runs) = self.moved_rows(area, changed, old, pixels, guess)?;
            let rows: u16 = runs.iter().map(|run| run.h).sum();
            (rows >= 32.max(changed.h / 3)).then_some(shift)
        };
        let guess = self.scroll.get(&tile.1).copied().unwrap_or(0);
        if let Some(shift) = verify(guess) {
            return shift;
        }
        // Look for the row with the most detail. It is the least likely to
        // match by accident.
        let stride = usize::from(area.w) * 4;
        let detail = |line: &[u8]| {
            let (p, _) = line.as_chunks::<4>();
            p.windows(2).filter(|pair| pair[0] != pair[1]).count()
        };
        let top = usize::from(changed.y - area.y);
        let Some((row, count)) = pixels
            .chunks_exact(stride)
            .enumerate()
            .skip(top)
            .take(changed.h.into())
            .map(|(row, line)| (row, detail(line)))
            .max_by_key(|(_, count)| *count)
        else {
            return 0;
        };
        if count < 8 {
            return 0;
        }
        let line = &pixels[row * stride..][..stride];
        let y = i32::from(area.y) + row as i32;
        let mut matches: Vec<i16> = self
            .previous
            .iter()
            .filter(|((_, col), _)| *col == tile.1)
            .flat_map(|(&(tile_row, _), old)| {
                let first = i32::from(tile_row * TILE_HEIGHT);
                old.chunks_exact(stride)
                    .enumerate()
                    .filter(|(_, other)| *other == line)
                    .map(move |(i, _)| (first + i as i32 - y) as i16)
            })
            .filter(|shift| *shift != 0)
            .collect();
        matches.sort_unstable_by_key(|shift| shift.unsigned_abs());
        matches.into_iter().take(4).find_map(verify).unwrap_or(0)
    }

    // Which of these rows the viewer only has an approximation of, as bits
    // starting from the first one.
    fn lossy_rows(&self, col: u16, y: u16, h: u16) -> u128 {
        if self.lossy.is_empty() {
            return 0;
        }
        (0..h).fold(0, |bits, i| {
            let row = y + i;
            let lossy = self
                .lossy
                .get(&(row / TILE_HEIGHT, col))
                .is_some_and(|l| l.rows >> (row % TILE_HEIGHT) & 1 != 0);
            bits | u128::from(lossy) << i
        })
    }

    // Copies of an approximation are no better than their source.
    fn copied_rows(&mut self, tile: Tile, dest: Area, source: u16) {
        let bits = self.lossy_rows(tile.1, source, dest.h);
        let quality = if bits == 0 {
            MOTION_QUALITY
        } else {
            let end = (source + dest.h - 1) / TILE_HEIGHT;
            (source / TILE_HEIGHT..=end)
                .filter_map(|row| self.lossy.get(&(row, tile.1)))
                .map(|l| l.quality)
                .min()
                .unwrap_or(MOTION_QUALITY)
        };
        self.exact_rows(tile, dest);
        if bits != 0 {
            let shift = dest.y % TILE_HEIGHT;
            self.approximate(tile, bits << shift, quality, Instant::now() + SETTLE);
        }
    }

    fn exact_rows(&mut self, tile: Tile, part: Area) {
        if let Some(lossy) = self.lossy.get_mut(&tile) {
            lossy.rows &= !rows_mask(part);
            if lossy.rows == 0 {
                self.lossy.remove(&tile);
            }
        }
    }

    fn approximate(&mut self, tile: Tile, rows: u128, quality: u8, due: Instant) {
        let lossy = self.lossy.entry(tile).or_insert(Lossy {
            rows: 0,
            quality,
            due,
        });
        lossy.quality = if lossy.rows & !rows == 0 {
            quality
        } else {
            lossy.quality.min(quality)
        };
        lossy.rows |= rows;
        lossy.due = lossy.due.max(due);
    }

    // A scrolling interior tile usually matches parts of just two old
    // tiles. Compare the contiguous spans before doing per-row damage
    // bounds and motion search. Every byte must match in stream order.
    fn shifted_tile(&self, area: Area, pixels: &[u8]) -> Option<u16> {
        let shift = *self.scroll.get(&(area.x / TILE_WIDTH))?;
        let source = area.y.checked_add_signed(shift)?;
        if shift == 0 || source + area.h > self.info.h {
            return None;
        }
        let stride = usize::from(area.w) * 4;
        let mut y = source;
        let mut remaining = pixels;
        while !remaining.is_empty() {
            let tile = self.previous.get(&(y / TILE_HEIGHT, area.x / TILE_WIDTH))?;
            let start = usize::from(y % TILE_HEIGHT) * stride;
            let count = remaining
                .len()
                .min(usize::from(TILE_HEIGHT - y % TILE_HEIGHT) * stride);
            if tile.get(start..start + count)? != &remaining[..count] {
                return None;
            }
            remaining = &remaining[count..];
            y += TILE_HEIGHT - y % TILE_HEIGHT;
        }
        Some(source)
    }

    // Find contiguous runs moving by the same amount, even across a caret
    // or floating toolbar. The source may cross a tile boundary. previous holds
    // the pixels sent so far, in stream order. Try the guess first.
    fn moved_rows(
        &self,
        tile: Area,
        changed: Area,
        old: &[u8],
        new: &[u8],
        guess: i16,
    ) -> Option<(i16, Vec<Area>)> {
        const PROBE: u16 = 8;
        if changed.h < 2 * PROBE || changed.bytes() < 512 {
            return None;
        }
        let stride = usize::from(tile.w) * 4;
        let top = changed.y - tile.y;
        let end = top + changed.h;
        let col = tile.x / TILE_WIDTH;
        let verify = |shift: i16| {
            let matches = |row: u16| {
                let Some(src) = (tile.y + row).checked_add_signed(shift) else {
                    return false;
                };
                let source = if src / TILE_HEIGHT == tile.y / TILE_HEIGHT {
                    old
                } else if let Some(other) = self.previous.get(&(src / TILE_HEIGHT, col)) {
                    other.as_slice()
                } else {
                    return false;
                };
                let from = usize::from(src % TILE_HEIGHT) * stride;
                let to = usize::from(row) * stride;
                source.get(from..from + stride) == Some(&new[to..to + stride])
            };
            // Count only rows still inside the window. Reject a bad
            // prediction as soon as matching half of them is impossible.
            let source = i32::from(changed.y) + i32::from(shift);
            let limit = (source + i32::from(changed.h)).min(i32::from(self.info.h));
            let eligible = (limit - source.max(0)).max(0) as u16;
            let mut runs = Vec::new();
            let mut matched = 0;
            let mut start = top;
            for row in top..=end {
                if row < end && matches(row) {
                    continue;
                }
                let h = row - start;
                // A short second run often consists only of blank lines.
                // Its copy and the extra patch can cost more than the text.
                // Keep short matches at clipped window edges.
                if h >= PROBE && (h >= 3 * PROBE || 2 * h >= eligible) {
                    // Bound both copy instructions and intervening patches.
                    if runs.len() == 4 {
                        return None;
                    }
                    runs.push(Area {
                        y: tile.y + start,
                        h,
                        ..tile
                    });
                    matched += h;
                }
                if 2 * (matched + end - row) < eligible {
                    return None;
                }
                start = row + 1;
            }
            // Stale motion can align several background bands by chance.
            // Require an anchor at either end of the actual damage.
            let anchored = runs.first()?.y == changed.y || {
                let last = runs.last()?;
                last.y + last.h == changed.y + changed.h
            };
            anchored.then_some((shift, runs))
        };
        if guess != 0
            && let Some(found) = verify(guess)
        {
            return Some(found);
        }

        // Search only this tile for a short run of matching scanlines. The
        // first and last dirty lines cannot match their old positions.
        let probe = |row: u16, other: u16| {
            let a = usize::from(row) * stride;
            let b = usize::from(other) * stride;
            let len = usize::from(PROBE) * stride;
            old[a..a + len] == new[b..b + len]
        };
        if let Some(src) = (top + 1..=tile.h - PROBE).find(|&y| probe(y, top))
            && let Some(found) = verify((src - top) as i16)
        {
            return Some(found);
        }
        let bottom = end - PROBE;
        let src = (0..bottom).rev().find(|&y| probe(y, bottom))?;
        verify(-((bottom - src) as i16))
    }

    fn mark(&mut self, r: x::Rectangle) {
        let x = r.x.max(0) as u16;
        let y = r.y.max(0) as u16;
        let bottom = y.saturating_add(r.height).min(self.info.h);
        let right = x.saturating_add(r.width).min(self.info.w);
        if y >= bottom {
            return;
        }
        for row in y / TILE_HEIGHT..bottom.div_ceil(TILE_HEIGHT) {
            let top = row * TILE_HEIGHT;
            let lines = y.saturating_sub(top)..(bottom - top).min(TILE_HEIGHT);
            for col in x / TILE_WIDTH..right.div_ceil(TILE_WIDTH) {
                self.dirty
                    .entry((row, col))
                    .and_modify(|dirty| {
                        dirty.lines.start = dirty.lines.start.min(lines.start);
                        dirty.lines.end = dirty.lines.end.max(lines.end);
                    })
                    .or_insert_with(|| Dirty {
                        lines: lines.clone(),
                        since: self.repaint,
                    });
                self.planned = false;
            }
        }
    }

    fn waiting(&self) -> bool {
        self.stale || !self.dirty.is_empty()
    }

    // The app may still be drawing.
    fn settling(&self, now: Instant) -> bool {
        self.dirty.is_empty() && self.drawing.is_some_and(|(_, look)| look > now)
    }

    fn dirty_pixels(&self) -> usize {
        self.dirty
            .iter()
            .map(|(&tile, dirty)| dirty.lines.len() * usize::from(self.area(tile).w))
            .sum()
    }
    fn capture(
        &mut self,
        c: &X,
        shared: Option<&SharedImages>,
        batch: &mut Batch,
        pace: &Pace,
    ) -> Result<()> {
        // Pipeline local X requests, but keep the work per window bounded.
        // Stop at the same batch limit even for incompressible images.
        let depth = if pace.limit < flow::FRAME / 2 {
            2
        } else if self.scroll.values().all(|shift| *shift == 0) {
            4
        } else {
            PIPELINE
        };
        let depth = match self.separate {
            0 => depth,
            n => depth.min(n),
        };
        let mut requests = Vec::with_capacity(depth);
        for (slot, &tile) in self.order.iter().take(depth).enumerate() {
            let mut area = self.area(tile);
            let lines = &self.dirty[&tile].lines;
            let height = lines.end - lines.start;
            if height > 0 && height <= 32 && height < area.h && self.previous.contains_key(&tile) {
                area.y += lines.start;
                area.h = height;
            }
            requests.push((area, self.request(c, shared, slot, area)?));
        }
        for (area, request) in requests {
            let tile = self.order.pop_front().unwrap();
            self.dirty.remove(&tile);
            self.partial |= self.separate == 0;
            self.separate = self.separate.saturating_sub(1);
            let Some(pixels) = self.receive(request, area)? else {
                continue;
            };
            let top = tile.0 * TILE_HEIGHT;
            if area.h < TILE_HEIGHT.min(self.info.h - top) {
                // Only tiles sent before are eligible for a short read.
                // Preserve all other rows for later copy operations.
                let start = usize::from(area.y - top) * usize::from(area.w) * 4;
                let old = &mut self.previous.get_mut(&tile).unwrap()[start..start + pixels.len()];
                let mut parts = Vec::new();
                changed_parts(area, old, &pixels, &mut parts);
                old.copy_from_slice(&pixels);
                for part in parts {
                    self.send_exact(tile, area, part, &pixels, batch, pace);
                }
                self.spare = pixels;
            } else {
                self.encode(tile, area, pixels, batch, pace)?;
            }
            if batch.len() >= pace.limit {
                break;
            }
        }
        Ok(())
    }

    fn send_exact(
        &mut self,
        tile: Tile,
        area: Area,
        part: Area,
        pixels: &[u8],
        batch: &mut Batch,
        pace: &Pace,
    ) {
        wire::append(
            batch.bytes(),
            self.info.id,
            part,
            &crop(area, part, pixels),
            pace.extended,
        );
        if part.w == area.w {
            self.exact_rows(tile, part);
        }
    }

    // Text and simple graphics are always exact. Photos that keep changing,
    // or that would hold up everything else on this connection, start as a
    // preview. The exact pixels follow once the area has settled.
    fn preview(
        &mut self,
        tile: Tile,
        part: Area,
        data: &[u8],
        pace: &Pace,
    ) -> Option<(u8, Instant)> {
        if !pace.extended
            || part.w < 32
            || part.h < 16
            || data.len() < 12 * 1024
            || !codec::photographic(data)
        {
            return None;
        }
        let now = Instant::now();
        let motion = self.motion.entry(tile).or_insert(Motion {
            count: 0,
            last: now,
        });
        let gap = now - motion.last;
        // Another part of the same repaint is not motion.
        if gap > Duration::from_millis(4) {
            motion.count = if gap < Duration::from_millis(300) {
                motion.count.saturating_add(1)
            } else {
                0
            };
            motion.last = now;
        }
        if motion.count >= 2 {
            let pause = (gap * 2).clamp(SETTLE, 4 * SETTLE);
            Some((pace.quality.unwrap_or(MOTION_QUALITY), now + pause))
        } else {
            Some((pace.quality?, now + SETTLE / 3))
        }
    }

    // When the next approximation can be replaced. Tiles with new damage
    // are repainted anyway.
    fn refinement_due(&self) -> Option<Instant> {
        self.lossy
            .iter()
            .filter(|(tile, _)| !self.dirty.contains_key(tile))
            .map(|(_, lossy)| lossy.due)
            .min()
    }

    // Replace part of one approximation, the roughest first. Everything is
    // in memory, so this needs no capture. Returns false when none is due.
    fn refine(&mut self, batch: &mut Batch, pace: &Pace, flow: &flow::Flow) -> Result<bool> {
        let now = Instant::now();
        let Some((&tile, lossy)) = self
            .lossy
            .iter()
            .filter(|(tile, lossy)| lossy.due <= now && !self.dirty.contains_key(tile))
            .min_by_key(|(_, lossy)| lossy.quality)
        else {
            return Ok(false);
        };
        let (rows, quality) = (lossy.rows, lossy.quality);
        let area = self.area(tile);
        let Some(pixels) = self.previous.remove(&tile) else {
            self.lossy.remove(&tile);
            return Ok(true);
        };
        let mut parts = Vec::new();
        let mut rest = rows;
        while rest != 0 {
            let top = rest.trailing_zeros() as u16;
            let h = (rest >> top).trailing_ones() as u16;
            let y = area.y + top;
            let part = Area { y, h, ..area };
            rest &= !rows_mask(part);
            parts.push(part);
        }
        // If exact pixels are still a while away, improve all of the rough
        // areas first.
        let pending: u32 = self.lossy.values().map(|l| l.rows.count_ones()).sum();
        let exact = f64::from(pending * u32::from(TILE_WIDTH)) * EXACT_BYTES;
        if quality < FINE_QUALITY - 10 && flow.seconds(exact) > 0.8 {
            for part in parts {
                let image = codec::jpeg(&crop(area, part, &pixels), part, FINE_QUALITY)?;
                wire::preview(batch.bytes(), self.info.id, part, &image);
            }
            self.lossy.get_mut(&tile).unwrap().quality = FINE_QUALITY;
        } else {
            // A strip that fits, so that input never waits for a whole tile.
            let mut part = parts[0];
            let fits = pace.limit as f64 / (f64::from(part.w) * EXACT_BYTES);
            part.h = part.h.min((fits as u16).max(16));
            self.send_exact(tile, area, part, &pixels, batch, pace);
        }
        self.previous.insert(tile, pixels);
        Ok(true)
    }

    fn encode(
        &mut self,
        tile: Tile,
        area: Area,
        pixels: Vec<u8>,
        batch: &mut Batch,
        pace: &Pace,
    ) -> Result<()> {
        let mut parts = Vec::new();
        if let Some(previous) = self.previous.get(&tile) {
            if *previous == pixels {
                self.spare = pixels;
                return Ok(());
            }
            if let Some(source) = self.shifted_tile(area, &pixels) {
                self.copied_rows(tile, area, source);
                batch.copy_rows(self.info.id, area, source);
                self.spare = self.previous.insert(tile, pixels).unwrap();
                return Ok(());
            }
            // A scroll can span an unchanged band. Try the entire damage
            // rectangle before deciding to send the separate pixel patches.
            let guess = self.scroll.get(&tile.1).copied().unwrap_or(0);
            if let Some(changed) = changed_parts(area, previous, &pixels, &mut parts)
                && let Some((shift, mut runs)) =
                    self.moved_rows(area, changed, previous, &pixels, guess)
            {
                let start = changed.y;
                let end = start + changed.h;
                parts.clear();
                // Only compare the uncovered rows. Their horizontal bounds
                // are often much narrower than the scrolling region.
                let starts = std::iter::once(start).chain(runs.iter().map(|r| r.y + r.h));
                let ends = runs.iter().map(|r| r.y).chain([end]);
                for (y, bottom) in starts.zip(ends) {
                    if bottom > y {
                        let rest = Area {
                            y,
                            h: bottom - y,
                            ..area
                        };
                        changed_parts(
                            rest,
                            &crop(area, rest, previous),
                            &crop(area, rest, &pixels),
                            &mut parts,
                        );
                    }
                }
                // The viewer copies in place. Read every source before any
                // patch overwrites it, bottom first for downward motion.
                if shift < 0 {
                    runs.reverse();
                }
                // Repaints of a single tile were not searched in advance.
                // A short match says little about the rest of the column.
                if guess == 0 && runs.iter().map(|run| run.h).sum::<u16>() >= 32 {
                    self.scroll.insert(tile.1, shift);
                }
                for dest in runs {
                    let source = dest.y.checked_add_signed(shift).unwrap();
                    self.copied_rows(tile, dest, source);
                    batch.copy_rows(self.info.id, dest, source);
                }
            }
        } else {
            parts.push(area);
        }
        for part in parts {
            let preview = {
                let data = crop(area, part, &pixels);
                match self.preview(tile, part, &data, pace) {
                    Some((quality, due)) => {
                        Some((codec::jpeg(&data, part, quality)?, quality, due))
                    }
                    None => None,
                }
            };
            if let Some((image, quality, due)) = preview {
                wire::preview(batch.bytes(), self.info.id, part, &image);
                self.approximate(tile, rows_mask(part), quality, due);
            } else {
                self.send_exact(tile, area, part, &pixels, batch, pace);
            }
        }
        if let Some(old) = self.previous.insert(tile, pixels) {
            self.spare = old;
        }
        Ok(())
    }
}

// The bits of a tile's rows covered by a part of it.
fn rows_mask(part: Area) -> u128 {
    (u128::MAX >> (TILE_HEIGHT - part.h)) << (part.y % TILE_HEIGHT)
}
fn flush_batch(
    out: &mut impl Write,
    encoder: &mut wire::Encoder,
    batch: &mut Batch,
) -> Result<usize> {
    let batch = batch.bytes();
    if batch.is_empty() {
        return Ok(0);
    }
    let len = encoder.send_batch(out, batch)?;
    batch.clear();
    Ok(len)
}
enum ClipboardAction {
    Copy(u64),
    Receiving(u64),
    Paste(String),
}

struct Transfer {
    window: u32,
    expires: Instant,
    action: ClipboardAction,
}

struct Desktop {
    c: X,
    root: u32,
    atoms: Atoms,
    region: u32,
    windows: BTreeMap<u32, Surface>,
    icons: icons::Icons,
    cursors: Option<Vec<wire::Cursor>>,
    window_actions: bool,
    // The window owning the XSETTINGS selection, and its serial.
    xsettings: Option<(u32, u32)>,
    focus: u32,
    clipboard: Option<Transfer>,
    keymap: Vec<u32>,
    stride: usize,
    min_key: u8,
    held: BTreeMap<u8, u8>,
    mouse: BTreeSet<u8>,
    flow: flow::Flow,
    // The viewer reads extended patches. Switch over before the next frame.
    adaptive: bool,
    next_frame: u64,
    screen: (u16, u16),
}

impl Desktop {
    fn new(c: X) -> Result<Self> {
        let screen = &c.setup().roots[0];
        let root = screen.root;
        let screen = (screen.width_in_pixels, screen.height_in_pixels);
        let atoms = Atoms::new(&c)?.reply()?;
        c.composite_query_version(0, 4)?.reply()?;
        c.damage_query_version(1, 1)?.reply()?;
        c.xfixes_query_version(5, 0)?.reply()?;
        c.xfixes_select_cursor_input(root, CursorNotifyMask::DISPLAY_CURSOR)?
            .check()?;
        c.xtest_get_version(2, 2)?.reply()?;
        c.composite_redirect_subwindows(root, Redirect::MANUAL)?
            .check()?;
        c.change_window_attributes(
            root,
            &x::ChangeWindowAttributesAux::new().event_mask(
                x::EventMask::SUBSTRUCTURE_NOTIFY | x::EventMask::SUBSTRUCTURE_REDIRECT,
            ),
        )?
        .check()?;
        let region = c.generate_id()?;
        c.xfixes_create_region(region, &[])?.check()?;
        c.change_property32(
            x::PropMode::REPLACE,
            root,
            atoms._NET_SUPPORTED,
            x::AtomEnum::ATOM,
            &[atoms._NET_ACTIVE_WINDOW, atoms._NET_WM_ICON],
        )?;
        // Set again when a viewer opts in to window actions.
        c.delete_property(root, atoms._NET_SUPPORTING_WM_CHECK)?;
        let min_key = c.setup().min_keycode;
        let layout = c
            .get_keyboard_mapping(min_key, c.setup().max_keycode - min_key + 1)?
            .reply()?;
        // A transport may have died without forwarding key/button releases.
        let keys = c.query_keymap()?.reply()?.keys;
        for code in min_key..=c.setup().max_keycode {
            if keys[(code / 8) as usize] & (1 << (code % 8)) != 0 {
                c.xtest_fake_input(x::KEY_RELEASE_EVENT, code, CURRENT_TIME, NONE, 0, 0, 0)?;
            }
        }
        for b in 1..=9 {
            c.xtest_fake_input(x::BUTTON_RELEASE_EVENT, b, CURRENT_TIME, NONE, 0, 0, 0)?;
        }
        Ok(Self {
            c,
            root,
            atoms,
            region,
            screen,
            windows: BTreeMap::new(),
            icons: Default::default(),
            cursors: None,
            window_actions: false,
            xsettings: None,
            focus: 0,
            clipboard: None,
            held: Default::default(),
            mouse: Default::default(),
            keymap: layout.keysyms,
            min_key,
            stride: usize::from(layout.keysyms_per_keycode).max(1),
            flow: flow::Flow::new(Instant::now()),
            adaptive: false,
            next_frame: 0,
        })
    }

    fn serve(
        &mut self,
        out: &mut impl Write,
        rx: mpsc::Receiver<Input>,
        mut wake: UnixStream,
    ) -> Result<()> {
        let shared = SharedImages::new(&self.c).ok();
        let mut packer = zstd::bulk::Compressor::new(3)?;
        let mut encoder = wire::Encoder::new()?;
        let mut extended = false;
        let mut batch = Batch::default();
        let mut next = Instant::now();
        let windows = self.c.query_tree(self.root)?.reply()?.children;
        for id in windows {
            self.track(id, out, true)?;
        }
        let result = (|| -> Result<()> {
            loop {
                if self
                    .clipboard
                    .as_ref()
                    .is_some_and(|t| Instant::now() >= t.expires)
                {
                    self.finish_clipboard()?;
                }
                for _ in 0..512 {
                    let Some(event) = self.c.poll_for_event()? else {
                        break;
                    };
                    self.event(event, out)?;
                }
                // Apply queued input before spending a frame budget on capture.
                // Keep the drain bounded so motion cannot starve the display.
                let mut interactive = false;
                let handled = match rx.try_recv() {
                    Ok(e) => {
                        for e in std::iter::once(e).chain(rx.try_iter().take(128)) {
                            if matches!(
                                e,
                                Input::Key(..)
                                    | Input::Copy(..)
                                    | Input::Paste(..)
                                    | Input::Button(..)
                                    | Input::Wheel(..)
                            ) {
                                interactive = true;
                            }
                            self.input(e)?;
                        }
                        self.c.flush()?;
                        true
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => false,
                };
                self.flush_icons(out, &mut packer)?;
                if self.adaptive && !extended {
                    encoder.restart(out)?;
                    extended = true;
                }
                // Set while a frame has to wait for a receipt.
                let mut blocked = false;
                if Instant::now() >= next {
                    let now = Instant::now();
                    let deadline = now + Duration::from_millis(9);
                    let order = self.repaint_order();
                    let repaint = order.iter().any(|id| self.windows[id].waiting());
                    let refine = !repaint
                        && order
                            .iter()
                            .any(|id| self.windows[id].refinement_due().is_some_and(|t| t <= now));
                    // Refinements leave room for a response to input.
                    let room = if repaint {
                        self.flow.room()
                    } else if refine {
                        self.flow.spare_room()
                    } else {
                        0
                    };
                    blocked = (repaint || refine) && room == 0;
                    if room > 0 {
                        for &id in &order {
                            self.begin_repaint(id, now)?;
                        }
                    }
                    let dirty = order.iter().map(|id| self.windows[id].dirty_pixels()).sum();
                    let pace = Pace {
                        extended,
                        quality: preview_quality(&self.flow, dirty),
                        limit: room,
                    };
                    let mut size = 0;
                    // Round robin across all dirty windows, avoiding a long
                    // burst on the same connection as the editor.
                    let mut work = room > 0;
                    while work {
                        work = false;
                        for id in &order {
                            let s = self.windows.get_mut(id).unwrap();
                            let mut pause = false;
                            if !s.dirty.is_empty() {
                                s.plan(&self.c, shared.as_ref())?;
                                let separate = s.separate > 0;
                                s.capture(&self.c, shared.as_ref(), &mut batch, &pace)?;
                                // Let the viewer show a typed character now
                                // if the rest will take a while.
                                pause = separate
                                    && s.separate == 0
                                    && Pace::slow(&self.flow, s.dirty_pixels());
                            } else if !refine || !s.refine(&mut batch, &pace, &self.flow)? {
                                continue;
                            }
                            work = true;
                            if batch.len() >= room || refine {
                                size += flush_batch(out, &mut encoder, &mut batch)?;
                            }
                            if pause || size >= room || Instant::now() >= deadline {
                                work = false;
                                break;
                            }
                        }
                    }
                    // The last tiles of a repaint may turn out unchanged. The
                    // viewer still has to hear that it is complete.
                    let changed = size > 0 || batch.len() > 0;
                    let end = Instant::now();
                    let release = |s: &Surface| s.held && !s.incomplete(end);
                    let send = changed || order.iter().any(|id| release(&self.windows[id]));
                    if extended && send {
                        for &id in &order {
                            let s = self.windows.get_mut(&id).unwrap();
                            s.held = s.incomplete(end);
                            if s.held {
                                wire::hold(batch.bytes(), id);
                            }
                        }
                    }
                    size += flush_batch(out, &mut encoder, &mut batch)?;
                    if send {
                        self.next_frame = (self.next_frame + 1) & wire::SEQ_MASK;
                        wire::present(out, self.next_frame)?;
                        self.flow.sent(self.next_frame, size, Instant::now());
                        // Continue unfinished frames promptly. Only throttle
                        // the next repaint once the current one is delivered.
                        next = if refine
                            || order.iter().any(|id| !self.windows[id].dirty.is_empty())
                        {
                            Instant::now()
                        } else {
                            now + self.flow.interval()
                        };
                    }
                }
                out.flush()?;
                self.c.flush()?;
                if handled {
                    // A frame already in progress may predate the keystroke.
                    // Give its response the next turn without a timer delay.
                    if interactive {
                        next = Instant::now();
                    }
                    continue;
                }
                // Replies during capture may have pulled more events
                // into x11rb's queue, leaving the socket unreadable.
                if let Some(event) = self.c.poll_for_event()? {
                    self.event(event, out)?;
                    continue;
                }
                let deadline = self
                    .windows
                    .values()
                    .filter(|s| s.visible)
                    .filter_map(|s| {
                        if s.waiting() {
                            Some(
                                s.drawing
                                    .filter(|_| s.dirty.is_empty())
                                    .map_or(next, |(_, look)| look.max(next)),
                            )
                        } else {
                            s.refinement_due().map(|due| due.max(next))
                        }
                    })
                    .min()
                    .filter(|due| !blocked || *due > Instant::now());
                let timeout = deadline.map_or(Duration::from_millis(100), |t| {
                    t.saturating_duration_since(Instant::now())
                });
                if !timeout.is_zero() {
                    wait(&self.c, &mut wake, timeout)?;
                }
            }
            Ok(())
        })();
        self.release_keys()?;
        self.c.flush()?;
        result
    }

    // The focused window and popups come first. On every fourth frame they
    // come last, so that a video in front cannot freeze the others.
    fn repaint_order(&self) -> Vec<u32> {
        let mut order: Vec<_> = self
            .windows
            .values()
            .filter(|s| s.visible && (s.waiting() || !s.lossy.is_empty()))
            .map(|s| s.info.id)
            .collect();
        let front = |id: &u32| *id == self.focus || self.windows[id].info.popup;
        let yields = self.next_frame % 4 == 3;
        order.sort_by_key(|id| front(id) == yields);
        order
    }

    // Copy what changed since the last repaint, once that one is complete. If
    // it takes long, the newest pixels matter more than a single moment.
    fn begin_repaint(&mut self, id: u32, now: Instant) -> Result<()> {
        let Some(s) = self.windows.get_mut(&id) else {
            return Ok(());
        };
        if !s.stale || !s.visible || s.settling(now) || (!s.dirty.is_empty() && !s.overdue(now)) {
            return Ok(());
        }
        let fresh = s.dirty.is_empty();
        let (w, h) = (s.info.w, s.info.h);
        if s.drawn || s.drawing.is_none() {
            s.drawn = false;
            // The list of changes and the pixels must be from the same moment.
            self.c.grab_server()?;
            if s.drawing.is_some() {
                self.c.damage_subtract(s.damage, NONE, self.region)?;
                self.c
                    .xfixes_union_region(s.region, self.region, s.region)?;
            } else {
                self.c.damage_subtract(s.damage, NONE, s.region)?;
            }
            if !s.blank {
                self.c.xfixes_set_gc_clip_region(s.gc, s.region, 0, 0)?;
            }
            self.c
                .copy_area(s.pixmap, s.snapshot, s.gc, 0, 0, 0, 0, w, h)?;
            self.c.ungrab_server()?;
            if let Some((began, look)) = &mut s.drawing
                && now < *began + DRAWING
            {
                *look = now + QUIET;
                self.c.flush()?;
                return Ok(());
            }
        }
        let full = x::Rectangle {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let mut changes = vec![full];
        if !std::mem::take(&mut s.blank) {
            let Ok(region) = self.c.xfixes_fetch_region(s.region)?.reply() else {
                return Ok(());
            };
            changes = region.rectangles;
            let pixels = |r: &x::Rectangle| u32::from(r.width) * u32::from(r.height);
            let large = changes.iter().map(pixels).sum::<u32>() > 8 * 1024;
            if fresh && s.drawing.is_none() && large {
                s.drawing = Some((now, now + QUIET));
                return Ok(());
            }
            if changes.len() > 256 {
                changes = vec![region.extents];
            }
        }
        if fresh {
            s.began = now;
            s.partial = false;
        }
        s.stale = false;
        s.drawing = None;
        for rect in changes {
            s.mark(rect);
        }
        Ok(())
    }

    fn title(&self, id: u32) -> Result<String> {
        for atom in [self.atoms._NET_WM_NAME, self.atoms.WM_NAME] {
            if let Ok(p) = self
                .c
                .get_property(false, id, atom, x::AtomEnum::ANY, 0, 512)?
                .reply()
                && !p.value.is_empty()
            {
                return Ok(String::from_utf8_lossy(&p.value)
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect());
            }
        }
        Ok("Remote application".into())
    }
    // WM_CLASS holds an instance name and then the class, both with a NUL.
    fn app(&self, id: u32) -> Result<Option<String>> {
        let reply = self
            .c
            .get_property(false, id, x::AtomEnum::WM_CLASS, x::AtomEnum::STRING, 0, 64)?
            .reply();
        Ok(reply.ok().and_then(|p| {
            let class = p.value.split(|b| *b == 0).nth(1)?;
            let name: String = String::from_utf8_lossy(class)
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            (!name.is_empty()).then_some(name)
        }))
    }

    // Toolkits only hand their title bar to a window manager that names
    // itself and lists the request.
    fn advertise_window_actions(&mut self) -> Result<()> {
        if std::mem::replace(&mut self.window_actions, true) {
            return Ok(());
        }
        let check = self.c.generate_id()?;
        self.c.create_window(
            0,
            check,
            self.root,
            -1,
            -1,
            1,
            1,
            0,
            x::WindowClass::INPUT_ONLY,
            0,
            &x::CreateWindowAux::new().override_redirect(1),
        )?;
        for window in [check, self.root] {
            self.c.change_property32(
                x::PropMode::REPLACE,
                window,
                self.atoms._NET_SUPPORTING_WM_CHECK,
                x::AtomEnum::WINDOW,
                &[check],
            )?;
        }
        self.c.change_property8(
            x::PropMode::REPLACE,
            check,
            self.atoms._NET_WM_NAME,
            self.atoms.UTF8_STRING,
            b"VTCode",
        )?;
        self.c.change_property32(
            x::PropMode::REPLACE,
            self.root,
            self.atoms._NET_SUPPORTED,
            x::AtomEnum::ATOM,
            &[
                self.atoms._NET_ACTIVE_WINDOW,
                self.atoms._NET_WM_ICON,
                self.atoms._NET_SUPPORTING_WM_CHECK,
                self.atoms._NET_WM_MOVERESIZE,
                self.atoms._NET_WM_STATE,
                self.atoms._NET_WM_STATE_FULLSCREEN,
                self.atoms._NET_WM_STATE_MAXIMIZED_HORZ,
                self.atoms._NET_WM_STATE_MAXIMIZED_VERT,
            ],
        )?;
        Ok(())
    }

    fn window_action(&self, e: &x::ClientMessageEvent) -> Option<wire::WindowAction> {
        use wire::WindowAction::*;
        let data = e.data.as_data32();
        if e.type_ == self.atoms.WM_CHANGE_STATE {
            // IconicState
            return (data[0] == 3).then_some(Minimize);
        }
        if e.type_ == self.atoms._NET_WM_MOVERESIZE {
            return match data[2] {
                edge @ 0..=7 => Some(Resize(edge as u8)),
                8 => Some(Move),
                _ => None,
            };
        }
        if e.type_ != self.atoms._NET_WM_STATE {
            return None;
        }
        let on = match data[0] {
            0 => Some(false),
            1 => Some(true),
            2 => None,
            _ => return None,
        };
        let states = &data[1..3];
        if states.contains(&self.atoms._NET_WM_STATE_FULLSCREEN) {
            Some(Fullscreen(on))
        } else if states.contains(&self.atoms._NET_WM_STATE_MAXIMIZED_VERT)
            && states.contains(&self.atoms._NET_WM_STATE_MAXIMIZED_HORZ)
        {
            Some(Maximize(on))
        } else {
            None
        }
    }

    // Apps draw their own restore button from this property. Keep any
    // other states they set, such as modal.
    fn set_state(&self, id: u32, maximized: bool, fullscreen: bool) -> Result<()> {
        let a = &self.atoms;
        let shown = [
            (a._NET_WM_STATE_MAXIMIZED_VERT, maximized),
            (a._NET_WM_STATE_MAXIMIZED_HORZ, maximized),
            (a._NET_WM_STATE_FULLSCREEN, fullscreen),
        ];
        let current = self
            .c
            .get_property(false, id, a._NET_WM_STATE, x::AtomEnum::ATOM, 0, 64)?
            .reply();
        let mut states: Vec<u32> = current
            .ok()
            .and_then(|p| Some(p.value32()?.collect()))
            .unwrap_or_default();
        states.retain(|s| shown.iter().all(|(atom, _)| atom != s));
        states.extend(shown.iter().filter(|(_, on)| *on).map(|(atom, _)| *atom));
        self.c.change_property32(
            x::PropMode::REPLACE,
            id,
            a._NET_WM_STATE,
            x::AtomEnum::ATOM,
            &states,
        )?;
        Ok(())
    }

    fn track(&mut self, id: u32, out: &mut impl Write, mapped: bool) -> Result<()> {
        if self.windows.contains_key(&id) || self.windows.len() >= 128 {
            return Ok(());
        }
        let Ok(a) = self.c.get_window_attributes(id)?.reply() else {
            return Ok(());
        };
        if a.class == x::WindowClass::INPUT_ONLY || a.map_state != x::MapState::VIEWABLE {
            return Ok(());
        }
        let Ok(g) = self.c.get_geometry(id)?.reply() else {
            return Ok(());
        };
        let allocated: usize = self
            .windows
            .values()
            .map(|s| usize::from(s.info.w) * usize::from(s.info.h))
            .sum();
        if !wire::dimensions(g.width, g.height)
            || !matches!(g.depth, 24 | 32)
            || allocated + usize::from(g.width) * usize::from(g.height) > wire::MAX_PIXELS * 3
        {
            return Ok(());
        }
        let pixmap = self.c.generate_id()?;
        if self
            .c
            .composite_name_window_pixmap(id, pixmap)?
            .check()
            .is_err()
        {
            return Ok(());
        }
        let damage = self.c.generate_id()?;
        if self
            .c
            .damage_create(damage, id, ReportLevel::NON_EMPTY)?
            .check()
            .is_err()
        {
            self.c.free_pixmap(pixmap)?;
            return Ok(());
        }
        let (snapshot, gc) = (self.c.generate_id()?, self.c.generate_id()?);
        let region = self.c.generate_id()?;
        self.c.xfixes_create_region(region, &[])?;
        self.c
            .create_pixmap(g.depth, snapshot, self.root, g.width, g.height)?;
        let options = x::CreateGCAux::new().graphics_exposures(0);
        self.c.create_gc(gc, snapshot, &options)?;
        self.c.change_window_attributes(
            id,
            &x::ChangeWindowAttributesAux::new().event_mask(x::EventMask::PROPERTY_CHANGE),
        )?;
        let owner = self
            .c
            .get_property(
                false,
                id,
                self.atoms.WM_TRANSIENT_FOR,
                x::AtomEnum::WINDOW,
                0,
                1,
            )?
            .reply()
            .ok()
            .and_then(|p| p.value32()?.next())
            .filter(|p| *p != self.root);
        let app = self.app(id)?;
        let info = Window {
            id,
            app,
            title: self.title(id)?,
            x: g.x,
            y: g.y,
            w: g.width,
            h: g.height,
            popup: a.override_redirect,
            parent: owner
                .or_else(|| (a.override_redirect && self.focus != 0).then_some(self.focus)),
        };
        wire::send(out, &Update::Show(info.clone()))?;
        let s = Surface {
            info,
            pixmap,
            damage,
            snapshot,
            gc,
            blank: true,
            visible: true,
            stale: true,
            region,
            drawing: None,
            drawn: false,
            dirty: Default::default(),
            began: Instant::now(),
            order: Default::default(),
            separate: 0,
            partial: false,
            held: false,
            planned: false,
            repaint: 0,
            previous: Default::default(),
            lossy: Default::default(),
            motion: Default::default(),
            spare: Vec::new(),
            scroll: Default::default(),
        };
        self.windows.insert(id, s);
        // A resize replaces the composite pixmap, but the window is still
        // mapped. Raising it here would steal focus from a different app.
        if mapped && !a.override_redirect {
            self.icons.changed(id);
            self.c.change_property32(
                x::PropMode::REPLACE,
                id,
                self.atoms.WM_STATE,
                self.atoms.WM_STATE,
                &[1, 0],
            )?;
            self.activate(id)?;
        }
        Ok(())
    }
    fn forget(&mut self, id: u32) -> Result<bool> {
        if let Some(s) = self.windows.remove(&id) {
            self.c.damage_destroy(s.damage)?;
            self.c.free_pixmap(s.pixmap)?;
            self.c.free_gc(s.gc)?;
            self.c.free_pixmap(s.snapshot)?;
            self.c.xfixes_destroy_region(s.region)?;
            return Ok(true);
        }
        Ok(false)
    }
    fn hide(&mut self, id: u32, out: &mut impl Write) -> Result<()> {
        self.icons.remove(id);
        // A shortcut can destroy its own window before the native key-up
        // or focus-out arrives. XTEST state outlives both the app and its
        // terminal. Don't release on a resize that only replaced the pixmap.
        if self.focus == id {
            self.release_keys()?;
            self.focus = 0;
        }
        wire::send(out, &Update::Hide(id))?;
        Ok(())
    }
    fn event(&mut self, event: Event, out: &mut impl Write) -> Result<()> {
        match event {
            Event::MapRequest(e) => {
                self.c.map_window(e.window)?;
            }
            Event::MapNotify(e) => self.track(e.window, out, true)?,
            Event::UnmapNotify(x::UnmapNotifyEvent { window, .. })
            | Event::DestroyNotify(x::DestroyNotifyEvent { window, .. }) => {
                if self.forget(window)? {
                    self.hide(window, out)?;
                }
            }
            Event::ConfigureRequest(e) => {
                let mut a = x::ConfigureWindowAux::from_configure_request(&e);
                if let Some(w) = a.width {
                    a.width = Some(w.clamp(1, self.screen.0.into()));
                }
                if let Some(h) = a.height {
                    a.height = Some(h.clamp(1, self.screen.1.into()));
                }
                self.c.configure_window(e.window, &a)?;
            }
            Event::ConfigureNotify(e) => {
                if let Some(s) = self.windows.get_mut(&e.window) {
                    if (s.info.w, s.info.h) != (e.width, e.height) {
                        let visible = s.visible;
                        self.forget(e.window)?;
                        self.track(e.window, out, false)?;
                        match self.windows.get_mut(&e.window) {
                            Some(s) => s.visible = visible,
                            None => self.hide(e.window, out)?,
                        }
                    } else if (s.info.x, s.info.y) != (e.x, e.y) {
                        s.info.x = e.x;
                        s.info.y = e.y;
                        wire::send(out, &Update::Show(s.info.clone()))?;
                    }
                }
            }
            Event::PropertyNotify(e) if e.atom == self.atoms._NET_WM_ICON => {
                if self.windows.contains_key(&e.window) {
                    self.icons.changed(e.window);
                }
            }
            Event::PropertyNotify(e)
                if e.atom == self.atoms._NET_WM_NAME || e.atom == self.atoms.WM_NAME =>
            {
                if self.windows.contains_key(&e.window) {
                    let title = self.title(e.window)?;
                    if let Some(s) = self.windows.get_mut(&e.window)
                        && title != s.info.title
                    {
                        s.info.title = title;
                        wire::send(out, &Update::Show(s.info.clone()))?;
                    }
                }
            }
            Event::DamageNotify(e) => {
                if let Some(s) = self.windows.get_mut(&e.drawable)
                    && s.damage == e.damage
                {
                    s.stale = true;
                    s.drawn = true;
                }
            }
            Event::ClientMessage(e) if e.type_ == self.atoms._NET_ACTIVE_WINDOW => {
                self.activate(e.window)?
            }
            Event::ClientMessage(e)
                if self.window_actions
                    && e.format == 32
                    && self.windows.contains_key(&e.window)
                    && let Some(action) = self.window_action(&e) =>
            {
                wire::send(out, &Update::Action(e.window, action))?;
            }
            Event::XfixesCursorNotify(_) => {
                let image = self.c.xfixes_get_cursor_image()?.reply()?;
                if image.width <= 128
                    && image.height <= 128
                    && image.xhot < image.width
                    && image.yhot < image.height
                {
                    wire::Cursor {
                        width: image.width,
                        height: image.height,
                        x: image.xhot,
                        y: image.yhot,
                        argb: image.cursor_image,
                    }
                    .send(out, &mut self.cursors, self.adaptive)?;
                }
            }
            Event::XfixesSelectionNotify(e)
                if e.selection == self.atoms.CLIPBOARD
                    && e.owner != NONE
                    && let Some(t) = &mut self.clipboard
                    && e.window == t.window
                    && Instant::now() < t.expires
                    && let ClipboardAction::Copy(request) = t.action =>
            {
                // Only the first new owner after the copy key can answer.
                t.action = ClipboardAction::Receiving(request);
                self.c.convert_selection(
                    t.window,
                    self.atoms.CLIPBOARD,
                    self.atoms.UTF8_STRING,
                    self.atoms.VTCODE_CLIPBOARD,
                    e.timestamp,
                )?;
            }
            Event::SelectionNotify(e)
                if e.selection == self.atoms.CLIPBOARD
                    && e.target == self.atoms.UTF8_STRING
                    && let Some(t) = &self.clipboard
                    && e.requestor == t.window
                    && Instant::now() < t.expires
                    && let ClipboardAction::Receiving(request) = t.action =>
            {
                if e.property == self.atoms.VTCODE_CLIPBOARD {
                    let p = self
                        .c
                        .get_property(
                            true,
                            t.window,
                            e.property,
                            self.atoms.UTF8_STRING,
                            0,
                            (wire::MAX_CLIP / 4) as u32,
                        )?
                        .reply()?;
                    if p.bytes_after == 0
                        && p.format == 8
                        && p.type_ == self.atoms.UTF8_STRING
                        && !p.value.is_empty()
                        && let Ok(text) = String::from_utf8(p.value)
                    {
                        wire::send(out, &Update::Copied(request, text))?;
                    }
                }
                self.finish_clipboard()?;
            }
            Event::SelectionRequest(e)
                if e.selection == self.atoms.CLIPBOARD
                    && let Some(t) = &self.clipboard
                    && e.owner == t.window
                    && Instant::now() < t.expires
                    && let ClipboardAction::Paste(text) = &t.action =>
            {
                if self.provide_text(e, text)? {
                    self.finish_clipboard()?;
                }
            }
            Event::SelectionClear(e)
                if self.clipboard.as_ref().is_some_and(|t| e.owner == t.window) =>
            {
                self.finish_clipboard()?;
            }
            // A settings daemon started on this display takes over.
            Event::SelectionClear(e)
                if self.xsettings.is_some_and(|(window, _)| e.owner == window) =>
            {
                self.xsettings = None;
                self.c.destroy_window(e.owner)?;
            }
            _ => {}
        }
        Ok(())
    }

    // Running GTK apps, and those built on it like Firefox, follow the DPI
    // in XSETTINGS. Become its manager unless a settings daemon already is.
    fn publish_dpi(&mut self, dpi: u16) -> Result<()> {
        let selection = self.atoms._XSETTINGS_S0;
        let (window, serial) = match self.xsettings {
            Some((window, serial)) => (window, serial + 1),
            None => {
                if self.c.get_selection_owner(selection)?.reply()?.owner != NONE {
                    return Ok(());
                }
                let window = self.c.generate_id()?;
                self.c.create_window(
                    0,
                    window,
                    self.root,
                    -1,
                    -1,
                    1,
                    1,
                    0,
                    x::WindowClass::INPUT_ONLY,
                    0,
                    &x::CreateWindowAux::new().override_redirect(1),
                )?;
                self.c
                    .set_selection_owner(window, selection, CURRENT_TIME)?;
                if self.c.get_selection_owner(selection)?.reply()?.owner != window {
                    self.c.destroy_window(window)?;
                    return Ok(());
                }
                (window, 1)
            }
        };
        self.c.change_property8(
            x::PropMode::REPLACE,
            window,
            self.atoms._XSETTINGS_SETTINGS,
            self.atoms._XSETTINGS_SETTINGS,
            &xsettings(serial, dpi),
        )?;
        if self.xsettings.replace((window, serial)).is_none() {
            self.c.send_event(
                false,
                self.root,
                x::EventMask::STRUCTURE_NOTIFY,
                x::ClientMessageEvent::new(
                    32,
                    self.root,
                    self.atoms.MANAGER,
                    [CURRENT_TIME, selection, window, 0, 0],
                ),
            )?;
        }
        self.c.flush()?;
        Ok(())
    }

    fn finish_clipboard(&mut self) -> Result<()> {
        if let Some(t) = self.clipboard.take() {
            self.c.destroy_window(t.window)?;
        }
        Ok(())
    }

    fn clipboard_key(&mut self, code: u8, action: ClipboardAction) -> Result<()> {
        self.finish_clipboard()?;
        // A fresh XID scopes selection events to this gesture. Destroying
        // the window removes the subscription or relinquishes ownership
        // without clearing a newer selection owned by another app.
        let window = self.c.generate_id()?;
        self.c.create_window(
            0,
            window,
            self.root,
            0,
            0,
            1,
            1,
            0,
            x::WindowClass::INPUT_ONLY,
            0,
            &Default::default(),
        )?;
        let copying = matches!(action, ClipboardAction::Copy(_));
        if copying {
            self.c.xfixes_select_selection_input(
                window,
                self.atoms.CLIPBOARD,
                SelectionEventMask::SET_SELECTION_OWNER,
            )?;
        } else {
            self.c
                .set_selection_owner(window, self.atoms.CLIPBOARD, CURRENT_TIME)?;
        }
        self.clipboard = Some(Transfer {
            window,
            expires: Instant::now() + Duration::from_secs(2),
            action,
        });
        // Keep the physical release paired even on a different local layout.
        let text = (code != 118).then(|| {
            let letter = if copying { 'c' } else { 'v' };
            if self.held.contains_key(&50) || self.held.contains_key(&62) {
                letter.to_ascii_uppercase()
            } else {
                letter
            }
        });
        self.key(code, true, text)
    }

    // Toolkits may ask for TARGETS before requesting the actual text.
    fn provide_text(&self, e: x::SelectionRequestEvent, text: &str) -> Result<bool> {
        let mut property = if e.property == NONE {
            e.target
        } else {
            e.property
        };
        if e.target == self.atoms.TARGETS {
            self.c.change_property32(
                x::PropMode::REPLACE,
                e.requestor,
                property,
                x::AtomEnum::ATOM,
                &[
                    self.atoms.TARGETS,
                    self.atoms.UTF8_STRING,
                    x::AtomEnum::STRING.into(),
                ],
            )?;
        } else if e.target == self.atoms.UTF8_STRING || e.target == u32::from(x::AtomEnum::STRING) {
            self.c.change_property8(
                x::PropMode::REPLACE,
                e.requestor,
                property,
                e.target,
                text.as_bytes(),
            )?;
        } else {
            property = NONE;
        }
        self.c.send_event(
            false,
            e.requestor,
            x::EventMask::NO_EVENT,
            x::SelectionNotifyEvent {
                response_type: x::SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: e.time,
                requestor: e.requestor,
                selection: e.selection,
                target: e.target,
                property,
            },
        )?;
        Ok(property != NONE && e.target != self.atoms.TARGETS)
    }
    fn activate(&mut self, id: u32) -> Result<()> {
        if let Some(s) = self.windows.get(&id)
            && !s.info.popup
        {
            if self.focus != id {
                self.release_keys()?;
            }
            self.c.configure_window(
                id,
                &x::ConfigureWindowAux::new().stack_mode(x::StackMode::ABOVE),
            )?;
            self.c
                .set_input_focus(x::InputFocus::POINTER_ROOT, id, CURRENT_TIME)?;
            self.c.change_property32(
                x::PropMode::REPLACE,
                self.root,
                self.atoms._NET_ACTIVE_WINDOW,
                x::AtomEnum::WINDOW,
                &[id],
            )?;
            self.focus = id;
        }
        Ok(())
    }

    fn fake(&self, t: u8, detail: u8) -> Result<()> {
        self.c
            .xtest_fake_input(t, detail, CURRENT_TIME, NONE, 0, 0, 0)?;
        Ok(())
    }
    fn release_keys(&mut self) -> Result<()> {
        self.finish_clipboard()?;
        for (_, code) in std::mem::take(&mut self.held) {
            self.fake(x::KEY_RELEASE_EVENT, code)?;
        }
        for button in std::mem::take(&mut self.mouse) {
            self.fake(x::BUTTON_RELEASE_EVENT, button)?;
        }
        Ok(())
    }
    fn key(&mut self, physical: u8, down: bool, text: Option<char>) -> Result<()> {
        if !down {
            if let Some(code) = self.held.remove(&physical) {
                self.fake(x::KEY_RELEASE_EVENT, code)?;
            }
            return Ok(());
        }
        let shifted = self.held.contains_key(&50) || self.held.contains_key(&62);
        let mut code = physical;
        if let Some(ch) = text.filter(|c| !c.is_control()) {
            let sym = if u32::from(ch) <= 255 {
                u32::from(ch)
            } else {
                0x01000000 | u32::from(ch)
            };
            if let Some(index) = self
                .keymap
                .chunks(self.stride)
                .position(|row| row.get(usize::from(shifted)) == Some(&sym))
            {
                code = self.min_key + index as u8;
            } else if let Some(free) = (240..=254).find(|k| !self.held.values().any(|v| v == k)) {
                // A virtual key for a character outside the server's base layout.
                self.c.change_keyboard_mapping(1, free, 2, &[sym, sym])?;
                code = free;
            }
        }
        if code >= self.min_key {
            self.held.insert(physical, code);
            self.fake(x::KEY_PRESS_EVENT, code)?;
        }
        Ok(())
    }
    fn input(&mut self, msg: Input) -> Result<()> {
        match msg {
            Input::WindowIcons => self.icons.enable(self.windows.keys().copied()),
            Input::CacheCursors => {
                self.cursors.get_or_insert_with(Vec::new);
            }
            Input::WindowActions => self.advertise_window_actions()?,
            Input::State(id, maximized, fullscreen) if self.windows.contains_key(&id) => {
                self.set_state(id, maximized, fullscreen)?;
            }
            Input::Dpi(dpi @ 48..=768) => {
                // Xft clients read RESOURCE_MANAGER when they open their
                // display. Keep any unrelated resources across reconnects.
                let resources = self
                    .c
                    .get_property(
                        false,
                        self.root,
                        x::AtomEnum::RESOURCE_MANAGER,
                        x::AtomEnum::STRING,
                        0,
                        16384,
                    )?
                    .reply()?;
                if resources.bytes_after == 0 && (resources.format == 8 || resources.type_ == NONE)
                {
                    let mut updated = Vec::new();
                    for line in resources.value.split_inclusive(|&b| b == b'\n') {
                        if !line.trim_ascii_start().starts_with(b"Xft.dpi:") {
                            updated.extend_from_slice(line);
                        }
                    }
                    if !updated.is_empty() && !updated.ends_with(b"\n") {
                        updated.push(b'\n');
                    }
                    writeln!(&mut updated, "Xft.dpi: {dpi}")?;
                    if updated != resources.value {
                        self.c.change_property8(
                            x::PropMode::REPLACE,
                            self.root,
                            x::AtomEnum::RESOURCE_MANAGER,
                            x::AtomEnum::STRING,
                            &updated,
                        )?;
                    }
                }
                self.publish_dpi(dpi)?;
            }
            Input::Adaptive => self.adaptive = true,
            Input::Visible(id, visible) => {
                if let Some(s) = self.windows.get_mut(&id) {
                    s.visible = visible;
                }
            }
            // Frames are applied in order, so either covers all earlier ones.
            Input::Ack(seq) => self.flow.received(seq, true, Instant::now()),
            Input::Receipt(seq) => self.flow.received(seq, false, Instant::now()),
            Input::Focus(id, true) => self.activate(id)?,
            Input::Focus(id, false) if self.focus == id => self.release_keys()?,
            Input::Resize(id, w, h) if self.windows.contains_key(&id) && wire::dimensions(w, h) => {
                self.c.configure_window(
                    id,
                    &x::ConfigureWindowAux::new()
                        .width(u32::from(w.min(self.screen.0)))
                        .height(u32::from(h.min(self.screen.1))),
                )?;
            }
            Input::Move(id, x, y) => {
                if let Some(s) = self.windows.get(&id)
                    && !s.info.popup
                {
                    self.c.configure_window(
                        id,
                        &x::ConfigureWindowAux::new()
                            .x(x.clamp(0, self.screen.0.saturating_sub(s.info.w).into()))
                            .y(y.clamp(0, self.screen.1.saturating_sub(s.info.h).into())),
                    )?;
                }
            }
            Input::Wheel(id, x, y, button @ 4..=7, count @ 1..=10) => {
                for _ in 0..count {
                    self.input(Input::Button(id, x, y, button, true))?;
                    self.input(Input::Button(id, x, y, button, false))?;
                }
            }
            Input::Point(id, x, y) | Input::Button(id, x, y, _, _) => {
                if let Some(s) = self.windows.get(&id) {
                    let pos = &s.info;
                    let px = pos.x.saturating_add(x.min(pos.w - 1) as i16);
                    let py = pos.y.saturating_add(y.min(pos.h - 1) as i16);
                    if matches!(msg, Input::Button(_, _, _, _, true))
                        && self.focus != id
                        && !pos.popup
                    {
                        self.activate(id)?;
                    }
                    self.c.xtest_fake_input(
                        x::MOTION_NOTIFY_EVENT,
                        0,
                        CURRENT_TIME,
                        self.root,
                        px,
                        py,
                        0,
                    )?;
                    if let Input::Button(_, _, _, b, down) = msg {
                        if down {
                            self.mouse.insert(b);
                        } else {
                            self.mouse.remove(&b);
                        }
                        self.fake(
                            if down {
                                x::BUTTON_PRESS_EVENT
                            } else {
                                x::BUTTON_RELEASE_EVENT
                            },
                            b,
                        )?;
                    }
                }
            }
            Input::Key(id, code, down, text) if self.windows.contains_key(&id) => {
                self.key(code, down, text)?
            }
            Input::Close(id) if self.windows.contains_key(&id) => {
                let protocols = self
                    .c
                    .get_property(
                        false,
                        id,
                        self.atoms.WM_PROTOCOLS,
                        x::AtomEnum::ATOM,
                        0,
                        128,
                    )?
                    .reply();
                if protocols.ok().is_some_and(|p| {
                    p.value32()
                        .is_some_and(|mut a| a.any(|v| v == self.atoms.WM_DELETE_WINDOW))
                }) {
                    self.c.send_event(
                        false,
                        id,
                        x::EventMask::NO_EVENT,
                        x::ClientMessageEvent::new(
                            32,
                            id,
                            self.atoms.WM_PROTOCOLS,
                            [self.atoms.WM_DELETE_WINDOW, CURRENT_TIME, 0, 0, 0],
                        ),
                    )?;
                } else {
                    self.c.kill_client(id)?;
                }
            }
            Input::Copy(id, code, request)
                if self.focus == id && self.windows.contains_key(&id) =>
            {
                self.clipboard_key(code, ClipboardAction::Copy(request))?;
            }
            Input::Paste(id, code, text)
                if self.focus == id
                    && self.windows.contains_key(&id)
                    && !text.is_empty()
                    && text.len() <= wire::MAX_CLIP =>
            {
                self.clipboard_key(code, ClipboardAction::Paste(text))?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn remote_gui_xsettings_carry_the_font_dpi_in_the_documented_layout() {
    let data = xsettings(7, 144);
    // Byte order, serial and a single setting.
    assert_eq!(data[..12], [0, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0]);
    // An integer named Xft/DPI, padded to four bytes.
    assert_eq!(data[12..16], [0, 0, 7, 0]);
    assert_eq!(&data[16..24], b"Xft/DPI\0");
    assert_eq!(data[24..28], 7u32.to_le_bytes());
    assert_eq!(data[28..], (144 * 1024i32).to_le_bytes());
}
