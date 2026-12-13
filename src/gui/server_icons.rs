//! EWMH window icons belong to the window, independently of its pixmap.
use super::*;
use wire::ICON_SIZE;

#[derive(Default)]
pub(super) struct Icons {
    enabled: bool,
    dirty: BTreeSet<u32>,
    sent: BTreeMap<u32, Image>,
}

impl Icons {
    pub(super) fn enable(&mut self, windows: impl Iterator<Item = u32>) {
        if !self.enabled {
            self.enabled = true;
            self.dirty.extend(windows);
        }
    }

    pub(super) fn changed(&mut self, id: u32) {
        if self.enabled {
            self.dirty.insert(id);
        }
    }

    pub(super) fn remove(&mut self, id: u32) {
        self.dirty.remove(&id);
        self.sent.remove(&id);
    }
}

impl Desktop {
    pub(super) fn flush_icons(
        &mut self,
        out: &mut impl Write,
        encoder: &mut zstd::bulk::Compressor<'_>,
    ) -> Result<()> {
        // Coalesce property changes. Moving, resizing and repainting a
        // window do not invalidate its icon or resend the same bytes.
        while let Some(id) = self.icons.dirty.pop_first() {
            if self.windows.get(&id).is_none_or(|s| s.info.popup) {
                continue;
            }
            let Ok(property) = self
                .c
                .get_property(
                    false,
                    id,
                    self.atoms._NET_WM_ICON,
                    x::AtomEnum::CARDINAL,
                    0,
                    512 * 1024, // 2 MiB, enough for a full set through 512x512
                )?
                .reply()
            else {
                continue; // Already gone.
            };
            let image = property
                .value32()
                .and_then(|v| select_icon(&v.collect::<Vec<_>>()));
            if image.as_ref() == self.icons.sent.get(&id) {
                continue;
            }
            if let Some(image) = image {
                // Independent blocks keep icon data out of the pixel dictionary.
                let packed = encoder.compress(&image.rgba)?;
                wire::send(
                    out,
                    &Update::Icon {
                        id,
                        width: image.width,
                        height: image.height,
                        len: packed.len() as u32,
                    },
                )?;
                out.write_all(&packed)?;
                self.icons.sent.insert(id, image);
            } else {
                self.icons.sent.remove(&id);
                wire::send(
                    out,
                    &Update::Icon {
                        id,
                        width: 0,
                        height: 0,
                        len: 0,
                    },
                )?;
            }
        }
        Ok(())
    }
}

#[derive(PartialEq)]
struct Image {
    width: u16,
    height: u16,
    rgba: Vec<u8>,
}

// _NET_WM_ICON is a sequence of width, height, then ARGB CARDINALs.
// Prefer the smallest supplied image at least as large as the taskbar
// needs. Keep smaller images at their native size.
fn select_icon(mut words: &[u32]) -> Option<Image> {
    let target = usize::from(ICON_SIZE);
    let mut best = None;
    let mut best_score = (true, usize::MAX);
    while let &[w, h, ref rest @ ..] = words {
        let (w, h) = (w as usize, h as usize);
        let Some((pixels, tail)) = w.checked_mul(h).and_then(|n| rest.split_at_checked(n)) else {
            break;
        };
        words = tail;
        if w == 0 || h == 0 || w.max(h) > 1024 {
            continue;
        }
        let score = (w.min(h) < target, w.max(h).abs_diff(target));
        if score < best_score && pixels.iter().any(|&p| p >> 24 != 0) {
            best_score = score;
            best = Some((w, h, pixels));
        }
    }
    let (w, h, pixels) = best?;
    let scale = w.max(h).max(target);
    let width = (w * target / scale).max(1);
    let height = (h * target / scale).max(1);
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            // Average in premultiplied alpha to avoid dark borders on
            // transparent artwork. Return straight RGBA for native icons.
            let (mut r, mut g, mut b, mut alpha, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in y * h / height..(y + 1) * h / height {
                for sx in x * w / width..(x + 1) * w / width {
                    let [a, red, green, blue] = pixels[sy * w + sx].to_be_bytes().map(u32::from);
                    r += red * a;
                    g += green * a;
                    b += blue * a;
                    alpha += a;
                    n += 1;
                }
            }
            let color = |c: u32| ((c + alpha / 2) / alpha.max(1)) as u8;
            rgba.extend_from_slice(&[color(r), color(g), color(b), ((alpha + n / 2) / n) as u8]);
        }
    }
    Some(Image {
        width: width as u16,
        height: height as u16,
        rgba,
    })
}
