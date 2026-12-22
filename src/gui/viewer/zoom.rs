//! Output scale: remote pixels shown larger or smaller than they are,
//! without changing the size the remote app draws at.
use std::ops::Range;

pub const PRESETS: [u16; 5] = [100, 125, 150, 175, 200];
pub const MIN: u16 = 50;
pub const MAX: u16 = 400;
// The largest window the remote display accepts.
pub const REMOTE: (u32, u32) = (3840, 2160);

pub fn factor(percent: u16) -> f32 {
    f32::from(percent.clamp(MIN, MAX)) / 100.
}

/// The font DPI for a display scale, where 100% is 96 DPI.
pub fn dpi(percent: u16) -> u16 {
    ((96 * u32::from(percent) + 50) / 100) as u16
}

pub fn percent(zoom: f32) -> u16 {
    (zoom * 100.).round() as u16
}

/// Local pixels for a remote size.
pub fn local(remote: (u16, u16), zoom: f32) -> (u32, u32) {
    let at = |n: u16| ((f32::from(n) * zoom).round() as u32).max(1);
    (at(remote.0), at(remote.1))
}

/// The remote size that fills a local window. A minimized window stays 0.
pub fn remote(local: (u32, u32), zoom: f32) -> (u16, u16) {
    let at = |n: u32, max: u32| match n {
        0 => 0,
        n => ((n as f32 / zoom).round() as u32).clamp(1, max) as u16,
    };
    (at(local.0, REMOTE.0), at(local.1, REMOTE.1))
}

// For each output column or row: the two nearest source pixels and the
// weight of the second, out of 256.
fn taps(out: usize, src: usize, smooth: bool) -> Vec<(usize, usize, u32)> {
    let ratio = src as f64 / out as f64;
    (0..out)
        .map(|i| {
            let center = (i as f64 + 0.5) * ratio;
            if !smooth {
                let at = (center as usize).min(src - 1);
                return (at, at, 0);
            }
            let s = (center - 0.5).clamp(0., (src - 1) as f64);
            let a = s as usize;
            let b = (a + 1).min(src - 1);
            (a, b, ((s - a as f64) * 256.).round() as u32)
        })
        .collect()
}

// Mix two 0RGB pixels, two channels at a time.
fn mix(a: u32, b: u32, w: u32) -> u32 {
    if w == 0 {
        return a;
    }
    let v = 256 - w;
    let rb = ((a & 0xff00ff) * v + (b & 0xff00ff) * w) >> 8;
    let g = ((a & 0xff00) * v + (b & 0xff00) * w) >> 8;
    (rb & 0xff00ff) | (g & 0xff00)
}

/// Resamples a whole remote image into a window of another size. Whole
/// number scales copy pixels so they stay sharp; others are filtered.
pub struct Scaler {
    key: (usize, usize, usize, usize, bool),
    cols: Vec<(usize, usize, u32)>,
    rows: Vec<(usize, usize, u32)>,
}

impl Scaler {
    pub fn new(src: (usize, usize), out: (usize, usize), smooth: bool) -> Self {
        Self {
            key: (src.0, src.1, out.0, out.1, smooth),
            cols: taps(out.0, src.0, smooth),
            rows: taps(out.1, src.1, smooth),
        }
    }

    pub fn fits(&self, src: (usize, usize), out: (usize, usize), smooth: bool) -> bool {
        self.key == (src.0, src.1, out.0, out.1, smooth)
    }

    /// The output pixels that a changed source area can affect.
    pub fn reach(&self, x: Range<usize>, y: Range<usize>) -> (Range<usize>, Range<usize>) {
        let span = |taps: &[(usize, usize, u32)], src: &Range<usize>| {
            let hit = |&(a, b, _): &(usize, usize, u32)| src.contains(&a) || src.contains(&b);
            let start = taps.iter().position(hit).unwrap_or(0);
            let end = taps.iter().rposition(hit).map_or(start, |i| i + 1);
            start..end
        };
        (span(&self.cols, &x), span(&self.rows, &y))
    }

    pub fn fill(&self, out: &mut [u32], src: &[u32], x: Range<usize>, y: Range<usize>) {
        let (sw, ow) = (self.key.0, self.key.2);
        let cols = &self.cols[x.clone()];
        for row in y {
            let (a, b, wy) = self.rows[row];
            let top = &src[a * sw..][..sw];
            let bottom = &src[b * sw..][..sw];
            let line = &mut out[row * ow..][x.clone()];
            for (pixel, &(l, r, wx)) in line.iter_mut().zip(cols) {
                *pixel = mix(mix(top[l], top[r], wx), mix(bottom[l], bottom[r], wx), wy);
            }
        }
    }
}

#[test]
fn remote_gui_zoom_sizes_round_trip_and_respect_limits() {
    assert_eq!(local((800, 600), 1.5), (1200, 900));
    assert_eq!(remote((1200, 900), 1.5), (800, 600));
    assert_eq!(remote((1201, 901), 2.), (601, 451));
    assert_eq!(remote((0, 900), 2.), (0, 450));
    assert_eq!(remote((3840, 2160), 0.5), (3840, 2160));
    assert_eq!(local((1, 1), 0.5), (1, 1));
    assert_eq!(factor(10), 0.5);
    assert_eq!(factor(1000), 4.);
    assert_eq!(percent(factor(175)), 175);
    assert_eq!(
        [50, 100, 125, 150, 175, 200, 400].map(dpi),
        [48, 96, 120, 144, 168, 192, 384]
    );
}

#[test]
fn remote_gui_zoom_copies_whole_scales_and_filters_others() {
    let src: Vec<u32> = (0..12).map(|i| i * 0x0a0a0a).collect();
    let (sw, sh) = (4, 3);
    let draw = |out: (usize, usize), smooth| {
        let s = Scaler::new((sw, sh), out, smooth);
        let mut pixels = vec![0; out.0 * out.1];
        s.fill(&mut pixels, &src, 0..out.0, 0..out.1);
        (s, pixels)
    };
    // Twice the size repeats each pixel in a 2x2 block.
    let (_, double) = draw((8, 6), false);
    for y in 0..6 {
        for x in 0..8 {
            assert_eq!(double[y * 8 + x], src[(y / 2) * sw + x / 2]);
        }
    }
    // Filtering keeps flat areas flat and lands between neighbours.
    let flat = vec![0x336699; 12];
    let s = Scaler::new((sw, sh), (6, 5), true);
    let mut out = vec![0; 30];
    s.fill(&mut out, &flat, 0..6, 0..5);
    assert!(out.iter().all(|&p| p == 0x336699));
    let (s, smooth) = draw((6, 5), true);
    for (i, &p) in smooth.iter().enumerate() {
        let lo = src.iter().copied().min().unwrap();
        let hi = src.iter().copied().max().unwrap();
        assert!((lo..=hi).contains(&p), "{i}: {p:x}");
    }
    // Repainting only what a change can reach matches a full repaint.
    let mut changed = src.clone();
    changed[1 * sw + 2] = 0xffffff;
    let mut full = vec![0; 30];
    s.fill(&mut full, &changed, 0..6, 0..5);
    let (x, y) = s.reach(2..3, 1..2);
    let mut partial = smooth.clone();
    s.fill(&mut partial, &changed, x, y);
    assert_eq!(partial, full);
    assert_eq!(mix(0x00ff00, 0xff00ff, 128), 0x7f7f7f);
}
