//! Pixel encodings for photos and other detailed images. Text and flat
//! graphics never get here; the patch formats in `wire` suit them better.
use super::{Area, io};

// Predict each value from its left, upper and upper left neighbors, as in
// LOCO-I. Smooth areas and edges both leave residuals close to zero.
fn predict(left: u8, up: u8, corner: u8) -> u8 {
    if corner >= left.max(up) {
        left.min(up)
    } else if corner <= left.min(up) {
        left.max(up)
    } else {
        left.wrapping_add(up).wrapping_sub(corner)
    }
}

/// Append residuals for BGRX pixels, one plane at a time. Blue and red are
/// stored relative to green, which they usually follow closely.
#[cfg(any(test, target_os = "linux"))]
pub fn residuals(pixels: &[u8], width: usize, out: &mut Vec<u8>) {
    let (words, _) = pixels.as_chunks::<4>();
    out.reserve(words.len() * 3);
    let planes: [fn(&[u8; 4]) -> u8; 3] = [
        |p| p[1],
        |p| p[0].wrapping_sub(p[1]),
        |p| p[2].wrapping_sub(p[1]),
    ];
    let mut above = vec![0; width];
    for value in planes {
        above.fill(0);
        for row in words.chunks_exact(width) {
            let (mut left, mut corner) = (above[0], above[0]);
            for (p, up) in row.iter().zip(&mut above) {
                let v = value(p);
                out.push(v.wrapping_sub(predict(left, *up, corner)));
                corner = std::mem::replace(up, v);
                left = v;
            }
        }
    }
}

/// Undo `residuals`. Returns packed BGR.
pub fn restore(data: &[u8], a: Area) -> io::Result<Vec<u8>> {
    let width = usize::from(a.w);
    let count = a.bytes() / 4;
    if width == 0 || data.len() != count * 3 {
        return Err(io::Error::other("Invalid predicted pixel block"));
    }
    let mut planes = data.to_vec();
    let mut above = vec![0; width];
    for plane in planes.chunks_exact_mut(count) {
        above.fill(0);
        for row in plane.chunks_exact_mut(width) {
            let (mut left, mut corner) = (above[0], above[0]);
            for (v, up) in row.iter_mut().zip(&mut above) {
                *v = v.wrapping_add(predict(left, *up, corner));
                corner = std::mem::replace(up, *v);
                left = *v;
            }
        }
    }
    let (green, rest) = planes.split_at(count);
    let (blue, red) = rest.split_at(count);
    Ok(green
        .iter()
        .zip(blue)
        .zip(red)
        .flat_map(|((&g, &b), &r)| [b.wrapping_add(g), g, r.wrapping_add(g)])
        .collect())
}

/// Whether BGRX pixels look like a photo or a gradient. Text and controls
/// have a dominant background or few colors, whatever their antialiasing,
/// and must stay sharp.
#[cfg(any(test, target_os = "linux"))]
pub fn photographic(pixels: &[u8]) -> bool {
    let (words, _) = pixels.as_chunks::<4>();
    // An odd step visits different columns on successive rows.
    let step = (words.len() / 1021) | 1;
    let mut sample: Vec<u32> = words
        .iter()
        .step_by(step)
        .map(|&p| u32::from_le_bytes(p) & 0xffffff)
        .collect();
    sample.sort_unstable();
    let (mut common, mut distinct) = (0, 0);
    for run in sample.chunk_by(|a, b| a == b) {
        common = common.max(run.len());
        distinct += 1;
    }
    common * 4 < sample.len() && distinct * 4 > sample.len()
}

/// Compress BGRX pixels as a baseline JPEG.
#[cfg(any(test, target_os = "linux"))]
pub fn jpeg(pixels: &[u8], a: Area, quality: u8) -> io::Result<Vec<u8>> {
    use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, quality);
    // Full color resolution only pays off once the rest is this accurate.
    encoder.set_sampling_factor(if quality >= 85 {
        SamplingFactor::F_1_1
    } else {
        SamplingFactor::F_2_2
    });
    encoder
        .encode(pixels, a.w, a.h, ColorType::Bgra)
        .map_err(io::Error::other)?;
    Ok(out)
}

/// Decode a JPEG that must cover the area exactly. Returns packed BGR.
pub fn unjpeg(data: &[u8], a: Area) -> io::Result<Vec<u8>> {
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };
    let (w, h) = (usize::from(a.w), usize::from(a.h));
    // The peer chooses the header. Bound it before anything is allocated.
    let options = DecoderOptions::default()
        .set_max_width(w)
        .set_max_height(h)
        .jpeg_set_out_colorspace(ColorSpace::BGR);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    let pixels = decoder
        .decode()
        .map_err(|e| io::Error::other(e.to_string()))?;
    if decoder.dimensions() != Some((w, h)) || pixels.len() != w * h * 3 {
        return Err(io::Error::other("Unexpected image dimensions"));
    }
    Ok(pixels)
}

#[cfg(test)]
fn gradient(a: Area, noise: u32) -> Vec<u8> {
    let mut seed = 7u32;
    (0..u32::from(a.h))
        .flat_map(|y| (0..u32::from(a.w)).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = (seed >> 24) % noise;
            let v = [40 + x / 2 + n, 60 + y + n, 90 + (x + y) / 3 + n, 255];
            v.map(|c| c.min(255) as u8)
        })
        .collect()
}

#[test]
fn remote_gui_predicted_pixels_are_exact_and_smaller_for_photos() {
    for (w, h) in [(1, 1), (1, 9), (7, 1), (129, 67)] {
        let a = Area { x: 3, y: 5, w, h };
        for noise in [1, 9, 256] {
            let pixels = gradient(a, noise);
            let mut data = Vec::new();
            residuals(&pixels, w.into(), &mut data);
            let expected: Vec<u8> = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            assert_eq!(restore(&data, a).unwrap(), expected);
            assert!(restore(&data[1..], a).is_err());
            if w > 100 && noise == 9 {
                let size = |data: &[u8]| zstd::bulk::compress(data, 3).unwrap().len();
                assert!(size(&data) * 3 < size(&expected) * 2);
            }
        }
    }
}

#[test]
fn remote_gui_jpeg_previews_stay_close_and_reject_other_dimensions() {
    let a = Area {
        x: 0,
        y: 0,
        w: 133,
        h: 61,
    };
    let pixels = gradient(a, 5);
    for quality in [40, 90] {
        let data = jpeg(&pixels, a, quality).unwrap();
        assert!(data.len() * 8 < pixels.len());
        let decoded = unjpeg(&data, a).unwrap();
        // Blue, green and red must not trade places.
        for (p, q) in pixels.as_chunks::<4>().0.iter().zip(decoded.as_chunks().0) {
            let q: &[u8; 3] = q;
            assert!(p.iter().zip(q).all(|(a, b)| a.abs_diff(*b) < 24));
        }
        for other in [Area { w: 132, ..a }, Area { h: 62, ..a }] {
            assert!(unjpeg(&data, other).is_err());
        }
        assert!(unjpeg(&data[..40], a).is_err());
    }
}

#[test]
fn remote_gui_only_photos_count_as_photographic() {
    let a = Area {
        x: 0,
        y: 0,
        w: 256,
        h: 128,
    };
    assert!(photographic(&gradient(a, 20)));
    assert!(!photographic(&[9; 4096]));
    // Antialiased text has many shades over one background.
    let mut text = gradient(a, 200);
    for (i, p) in text.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if i * 7 % 10 < 4 {
            *p = [30, 30, 30, 255];
        }
    }
    assert!(!photographic(&text));
}
