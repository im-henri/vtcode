//! Numeric kernels of the inline completion model.
//!
//! Almost all of a token's cost is in these few loops. They live in their own
//! crate so that development and test builds can optimize them (see the
//! profile overrides in the application's Cargo.toml): unoptimized, the
//! intrinsics below are function calls and the model runs about fifty times
//! slower. Rust never reorders floating-point arithmetic, so the results are
//! the same at every optimization level.

/// Inner product, eight lanes at a time.
#[inline(always)]
pub fn dot_portable(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0f32; 8];
    let ((a_chunks, a_tail), (b_chunks, b_tail)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    for (x, y) in a_chunks.iter().zip(b_chunks) {
        for lane in 0..8 {
            lanes[lane] += x[lane] * y[lane];
        }
    }
    let tail: f32 = a_tail.iter().zip(b_tail).map(|(x, y)| x * y).sum();
    lanes.iter().sum::<f32>() + tail
}

/// Inner products of `query` with each row of `keys`, added to `output`.
pub fn dots(query: &[f32], keys: &[f32], output: &mut Vec<f32>) {
    #[inline(always)]
    fn each(query: &[f32], keys: &[f32], output: &mut Vec<f32>) {
        output.extend(
            keys.chunks_exact(query.len())
                .map(|key| dot_portable(query, key)),
        );
    }
    #[cfg(target_arch = "x86_64")]
    {
        // The same steps in the same order, eight at a time, so the results
        // are the same to the last bit.
        #[target_feature(enable = "avx2")]
        unsafe fn each_avx2(query: &[f32], keys: &[f32], output: &mut Vec<f32>) {
            each(query, keys, output);
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the required processor feature was just detected.
            unsafe { each_avx2(query, keys, output) };
            return;
        }
    }
    each(query, keys, output);
}

/// Inner product of a row of byte weights with values.
pub fn dot_bytes(weights: &[i8], values: &[f32]) -> f32 {
    let mut lanes = [0f32; 8];
    let ((w_chunks, w_tail), (x_chunks, x_tail)) =
        (weights.as_chunks::<8>(), values.as_chunks::<8>());
    for (w, x) in w_chunks.iter().zip(x_chunks) {
        for lane in 0..8 {
            lanes[lane] += f32::from(w[lane]) * x[lane];
        }
    }
    let tail: f32 = w_tail
        .iter()
        .zip(x_tail)
        .map(|(&w, x)| f32::from(w) * x)
        .sum();
    lanes.iter().sum::<f32>() + tail
}

/// Rows `start..end` of `matmul` before scaling, stored row by row:
/// `part[(row - start) * tokens + token]`.
pub fn product(
    weights: &[i8],
    cols: usize,
    input: &[f32],
    tokens: usize,
    start: usize,
    end: usize,
    part: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    if cols.is_multiple_of(8)
        && std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("fma")
    {
        // SAFETY: the required processor features were just detected, and
        // the shapes were checked by the caller.
        unsafe { product_avx2(weights, cols, input, tokens, start, end, part) };
        return;
    }
    for row in start..end {
        for token in 0..tokens {
            part[(row - start) * tokens + token] = dot_bytes(
                &weights[row * cols..][..cols],
                &input[token * cols..][..cols],
            );
        }
    }
}

/// Two weight rows against four tokens at a time: eight accumulators share
/// six loads per eight multiply-adds. Tokens left over (a single token most
/// of all, when the user types) take four rows at a time instead.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn product_avx2(
    weights: &[i8],
    cols: usize,
    input: &[f32],
    tokens: usize,
    start: usize,
    end: usize,
    part: &mut [f32],
) {
    use std::arch::x86_64::*;
    let sum = |value: __m256| {
        let mut lanes = [0f32; 8];
        // SAFETY: eight f32 values fit the array.
        unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), value) };
        lanes.iter().sum::<f32>()
    };
    // Eight byte weights as eight floats.
    // SAFETY (of its callers): `cell` points at eight readable bytes.
    let wide = |cell: *const i8| unsafe {
        _mm256_cvtepi32_ps(_mm256_cvtepi8_epi32(_mm_loadl_epi64(cell.cast())))
    };
    let pair_rows = start + (end - start) / 2 * 2;
    let quad_rows = start + (end - start) / 4 * 4;
    let full_tokens = tokens / 4 * 4;
    for row in (start..pair_rows).step_by(2) {
        let (w0, w1) = (
            &weights[row * cols..][..cols],
            &weights[(row + 1) * cols..][..cols],
        );
        for token in (0..full_tokens).step_by(4) {
            let x = [
                &input[token * cols..][..cols],
                &input[(token + 1) * cols..][..cols],
                &input[(token + 2) * cols..][..cols],
                &input[(token + 3) * cols..][..cols],
            ];
            // SAFETY: every slice holds `cols` values, a multiple of eight,
            // and loads are unaligned.
            unsafe {
                let mut acc = [_mm256_setzero_ps(); 8];
                for k in (0..cols).step_by(8) {
                    let a0 = wide(w0.as_ptr().add(k));
                    let a1 = wide(w1.as_ptr().add(k));
                    for (lane, x) in x.iter().enumerate() {
                        let value = _mm256_loadu_ps(x.as_ptr().add(k));
                        acc[lane] = _mm256_fmadd_ps(a0, value, acc[lane]);
                        acc[4 + lane] = _mm256_fmadd_ps(a1, value, acc[4 + lane]);
                    }
                }
                for lane in 0..4 {
                    part[(row - start) * tokens + token + lane] = sum(acc[lane]);
                    part[(row + 1 - start) * tokens + token + lane] = sum(acc[4 + lane]);
                }
            }
        }
    }
    for token in full_tokens..tokens {
        let x = &input[token * cols..][..cols];
        for row in (start..quad_rows).step_by(4) {
            let w = &weights[row * cols..][..4 * cols];
            // SAFETY: as above; `w` holds four rows of `cols` bytes.
            unsafe {
                let mut acc = [_mm256_setzero_ps(); 4];
                for k in (0..cols).step_by(8) {
                    let value = _mm256_loadu_ps(x.as_ptr().add(k));
                    for (lane, cell) in acc.iter_mut().enumerate() {
                        *cell =
                            _mm256_fmadd_ps(wide(w.as_ptr().add(lane * cols + k)), value, *cell);
                    }
                }
                for (lane, cell) in acc.iter().enumerate() {
                    part[(row + lane - start) * tokens + token] = sum(*cell);
                }
            }
        }
    }
    // The few cells at the edges.
    for row in start..end {
        for token in 0..tokens {
            let done = if token < full_tokens {
                row < pair_rows
            } else {
                row < quad_rows
            };
            if !done {
                part[(row - start) * tokens + token] = dot_bytes(
                    &weights[row * cols..][..cols],
                    &input[token * cols..][..cols],
                );
            }
        }
    }
}

/// One token's attention. For every head, the positions are weighed by how
/// well their key answers the query, and `out` gains the weighted mean of
/// their values. `keys` and `values` hold one row of `query.len()` cells per
/// position; `weights` is scratch space.
pub fn attend(
    query: &[f32],
    keys: &[f32],
    values: &[f32],
    heads: usize,
    scale: f32,
    out: &mut [f32],
    weights: &mut Vec<f32>,
) {
    let width = query.len();
    let head = width / heads;
    let count = keys.len() / width;
    weights.clear();
    weights.resize(heads * count, 0.);
    #[cfg(target_arch = "x86_64")]
    if head.is_multiple_of(8)
        && head <= 64
        && std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("fma")
    {
        // SAFETY: the required processor features were just detected, and
        // every row holds `width` cells.
        unsafe { attend_avx2(query, keys, values, heads, scale, out, weights) };
        return;
    }
    for part in 0..heads {
        let span = part * head..(part + 1) * head;
        let row = &mut weights[part * count..(part + 1) * count];
        for (weight, key) in row.iter_mut().zip(keys.chunks_exact(width)) {
            *weight = dot_portable(&query[span.clone()], &key[span.clone()]) * scale;
        }
        soften(row);
        for (weight, value) in row.iter().zip(values.chunks_exact(width)) {
            for (cell, value) in out[span.clone()].iter_mut().zip(&value[span.clone()]) {
                *cell += weight * value;
            }
        }
    }
}

/// `e^x` for eight values at once, for `x <= 0`, to about seven digits.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn exp8(x: std::arch::x86_64::__m256) -> std::arch::x86_64::__m256 {
    use std::arch::x86_64::*;
    let x = _mm256_max_ps(x, _mm256_set1_ps(-87.));
    // x = n ln 2 + r; e^x = 2^n e^r, with e^r from a short polynomial.
    let n = _mm256_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(_mm256_mul_ps(
        x,
        _mm256_set1_ps(std::f32::consts::LOG2_E),
    ));
    let r = _mm256_fnmadd_ps(n, _mm256_set1_ps(0.693_359_4), x);
    let r = _mm256_fnmadd_ps(n, _mm256_set1_ps(-2.121_944_4e-4), r);
    let mut y = _mm256_set1_ps(1.987_569_1e-4);
    for term in [
        1.398_199_9e-3,
        8.333_452e-3,
        4.166_579_6e-2,
        1.666_666_5e-1,
        0.5,
    ] {
        y = _mm256_fmadd_ps(y, r, _mm256_set1_ps(term));
    }
    let y = _mm256_add_ps(
        _mm256_fmadd_ps(y, _mm256_mul_ps(r, r), r),
        _mm256_set1_ps(1.),
    );
    let power = _mm256_slli_epi32::<23>(_mm256_add_epi32(
        _mm256_cvtps_epi32(n),
        _mm256_set1_epi32(127),
    ));
    _mm256_mul_ps(y, _mm256_castsi256_ps(power))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn attend_avx2(
    query: &[f32],
    keys: &[f32],
    values: &[f32],
    heads: usize,
    scale: f32,
    out: &mut [f32],
    weights: &mut [f32],
) {
    use std::arch::x86_64::*;
    let width = query.len();
    let head = width / heads;
    let lanes = head / 8;
    let count = keys.len() / width;
    let total = |value: __m256| {
        let mut cells = [0f32; 8];
        // SAFETY: eight f32 values fit the array.
        unsafe { _mm256_storeu_ps(cells.as_mut_ptr(), value) };
        cells.iter().sum::<f32>()
    };
    // SAFETY: `keys` and `values` hold `count` rows of `width` cells,
    // `weights` holds `heads * count` cells, `out` holds `width`; loads and
    // stores are unaligned.
    unsafe {
        // How well each position's key answers the query, head by head.
        for position in 0..count {
            for part in 0..heads {
                let asked = query.as_ptr().add(part * head);
                let key = keys.as_ptr().add(position * width + part * head);
                let mut sum = _mm256_setzero_ps();
                for lane in 0..lanes {
                    sum = _mm256_fmadd_ps(
                        _mm256_loadu_ps(asked.add(lane * 8)),
                        _mm256_loadu_ps(key.add(lane * 8)),
                        sum,
                    );
                }
                *weights.get_unchecked_mut(part * count + position) = total(sum) * scale;
            }
        }
        for part in 0..heads {
            let row = &mut weights[part * count..(part + 1) * count];
            let peak = row.iter().copied().fold(f32::MIN, f32::max);
            let whole = count / 8 * 8;
            let mut sums = _mm256_setzero_ps();
            for at in (0..whole).step_by(8) {
                let cell = row.as_mut_ptr().add(at);
                let value = exp8(_mm256_sub_ps(_mm256_loadu_ps(cell), _mm256_set1_ps(peak)));
                _mm256_storeu_ps(cell, value);
                sums = _mm256_add_ps(sums, value);
            }
            let mut sum = total(sums);
            for weight in &mut row[whole..] {
                *weight = (*weight - peak).exp();
                sum += *weight;
            }
            // The weighted sum of the values, divided by the weights' total.
            let mut mixed = [_mm256_setzero_ps(); 8];
            for (position, &weight) in row.iter().enumerate() {
                let weight = _mm256_set1_ps(weight);
                let value = values.as_ptr().add(position * width + part * head);
                for (lane, cell) in mixed.iter_mut().enumerate().take(lanes) {
                    *cell = _mm256_fmadd_ps(weight, _mm256_loadu_ps(value.add(lane * 8)), *cell);
                }
            }
            let inverse = _mm256_set1_ps(1. / sum);
            for (lane, cell) in mixed.iter().enumerate().take(lanes) {
                let target = out.as_mut_ptr().add(part * head + lane * 8);
                _mm256_storeu_ps(
                    target,
                    _mm256_fmadd_ps(*cell, inverse, _mm256_loadu_ps(target)),
                );
            }
        }
    }
}

pub fn normalize(input: &[f32], gain: &[f32], bias: &[f32], output: &mut Vec<f32>) {
    let mean = input.iter().sum::<f32>() / input.len() as f32;
    let variance = input.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / input.len() as f32;
    let inverse = 1. / (variance + 1e-5).sqrt();
    output.clear();
    output.extend(
        input
            .iter()
            .zip(gain.iter().zip(bias))
            .map(|(x, (gain, bias))| (x - mean) * inverse * gain + bias),
    );
}

/// Turn scores into probabilities.
pub fn soften(scores: &mut [f32]) {
    let peak = scores.iter().copied().fold(f32::MIN, f32::max);
    let mut total = 0.;
    for value in scores.iter_mut() {
        *value = (*value - peak).exp();
        total += *value;
    }
    for value in scores.iter_mut() {
        *value /= total;
    }
}

/// Turn each pair of cells of every head by an angle given as cosine and
/// sine, one per pair of a head.
pub fn rotate(cells: &mut [f32], turns: &[(f32, f32)]) {
    for part in cells.chunks_exact_mut(2 * turns.len()) {
        for (pair, &(cos, sin)) in part.as_chunks_mut::<2>().0.iter_mut().zip(turns) {
            let (a, b) = (pair[0], pair[1]);
            pair[0] = a * cos - b * sin;
            pair[1] = a * sin + b * cos;
        }
    }
}
