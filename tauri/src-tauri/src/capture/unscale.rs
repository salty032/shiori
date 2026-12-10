/// Maximum RMS residual (0..255) to accept the solved bilinear inverse image.
/// Matches `app/src/main/capture/unscale.ts` (`UNSCALE_MAX_RESIDUAL`).
pub const UNSCALE_MAX_RESIDUAL: f64 = 1.0;

const SMOOTH_WEIGHT: f64 = 1e-4;

struct Axis {
    idx0: Vec<usize>,
    idx1: Vec<usize>,
    w0: Vec<f64>,
    w1: Vec<f64>,
    diag_inv: Vec<f64>,
    lower: Vec<f64>,
    upper: Vec<f64>,
}

fn build_axis(m: usize, n: usize, display: usize, offset: usize) -> Option<Axis> {
    if m == 0 || n < 2 || display == 0 {
        return None;
    }
    let mut idx0 = vec![0usize; m];
    let mut idx1 = vec![0usize; m];
    let mut w0 = vec![0.0f64; m];
    let mut w1 = vec![0.0f64; m];
    let mut diag = vec![0.0f64; n];
    let mut off = vec![0.0f64; n - 1];

    for j in 0..m {
        let x = ((j + offset) as f64 + 0.5) * (n as f64) / (display as f64) - 0.5;
        let i = x.floor() as isize;
        let f = x - (i as f64);
        let a = i.clamp(0, (n - 1) as isize) as usize;
        let b = (i + 1).clamp(0, (n - 1) as isize) as usize;
        idx0[j] = a;
        idx1[j] = b;
        w0[j] = 1.0 - f;
        w1[j] = f;
        if a == b {
            diag[a] += 1.0;
        } else {
            diag[a] += (1.0 - f) * (1.0 - f);
            diag[b] += f * f;
            off[a] += (1.0 - f) * f;
        }
    }

    for i in 0..(n - 1) {
        diag[i] += SMOOTH_WEIGHT;
        diag[i + 1] += SMOOTH_WEIGHT;
        off[i] -= SMOOTH_WEIGHT;
    }

    let mut diag_inv = vec![0.0f64; n];
    let mut lower = vec![0.0f64; n];
    let mut prev = 0.0f64;
    for i in 0..n {
        let l = if i > 0 { off[i - 1] * prev } else { 0.0 };
        let d = diag[i] - if i > 0 { l * off[i - 1] } else { 0.0 };
        if !(d > 1e-12) {
            return None;
        }
        lower[i] = l;
        diag_inv[i] = 1.0 / d;
        prev = diag_inv[i];
    }

    Some(Axis {
        idx0,
        idx1,
        w0,
        w1,
        diag_inv,
        lower,
        upper: off,
    })
}

fn solve_line(ax: &Axis, y: &[f64], x: &mut [f64], rhs: &mut [f64]) {
    let n = x.len();
    rhs.fill(0.0);
    for j in 0..y.len() {
        rhs[ax.idx0[j]] += ax.w0[j] * y[j];
        rhs[ax.idx1[j]] += ax.w1[j] * y[j];
    }
    for i in 1..n {
        rhs[i] -= ax.lower[i] * rhs[i - 1];
    }
    x[n - 1] = rhs[n - 1] * ax.diag_inv[n - 1];
    for i in (0..(n - 1)).rev() {
        x[i] = (rhs[i] - ax.upper[i] * x[i + 1]) * ax.diag_inv[i];
    }
}

pub struct UnscaleResult {
    /// BGRA `out_w x out_h`
    pub bgra: Vec<u8>,
    pub residual: f64,
}

/// Inverts browser bilinear upscaling via separable tridiagonal least-squares (Thomas algorithm).
/// Direct Rust port of `app/src/main/capture/unscale.ts`.
pub fn unscale_bilinear(
    src_bgra: &[u8],
    src_w: usize,
    src_h: usize,
    out_w: usize,
    out_h: usize,
    inset: usize,
) -> Option<UnscaleResult> {
    if out_w < 2 || out_h < 2 || src_w < out_w || src_h < out_h {
        return None;
    }
    if src_bgra.len() < src_w * src_h * 4 {
        return None;
    }
    let ax = build_axis(src_w, out_w, src_w + 2 * inset, inset)?;
    let ay = build_axis(src_h, out_h, src_h + 2 * inset, inset)?;

    let mut tmp = vec![0.0f64; src_h * out_w * 3];
    {
        let mut y = vec![0.0f64; src_w];
        let mut x = vec![0.0f64; out_w];
        let mut rhs = vec![0.0f64; out_w];
        for r in 0..src_h {
            for c in 0..3 {
                let base = r * src_w * 4 + c;
                for j in 0..src_w {
                    y[j] = src_bgra[base + j * 4] as f64;
                }
                solve_line(&ax, &y, &mut x, &mut rhs);
                let tb = r * out_w * 3 + c;
                for i in 0..out_w {
                    tmp[tb + i * 3] = x[i];
                }
            }
        }
    }

    let mut out = vec![0u8; out_w * out_h * 4];
    {
        let mut y = vec![0.0f64; src_h];
        let mut x = vec![0.0f64; out_h];
        let mut rhs = vec![0.0f64; out_h];
        for col in 0..out_w {
            for c in 0..3 {
                for r in 0..src_h {
                    y[r] = tmp[(r * out_w + col) * 3 + c];
                }
                solve_line(&ay, &y, &mut x, &mut rhs);
                for r in 0..out_h {
                    out[(r * out_w + col) * 4 + c] = x[r].round().clamp(0.0, 255.0) as u8;
                }
            }
            for r in 0..out_h {
                out[(r * out_w + col) * 4 + 3] = 255;
            }
        }
    }

    let residual = reupscale_residual(&out, out_w, out_h, src_bgra, src_w, src_h, &ax, &ay);
    Some(UnscaleResult { bgra: out, residual })
}

fn reupscale_residual(
    out: &[u8],
    out_w: usize,
    out_h: usize,
    src: &[u8],
    src_w: usize,
    src_h: usize,
    ax: &Axis,
    ay: &Axis,
) -> f64 {
    let mut wide = vec![0.0f64; out_h * src_w * 3];
    for r in 0..out_h {
        let ob = r * out_w * 4;
        let wb = r * src_w * 3;
        for j in 0..src_w {
            let a = ob + ax.idx0[j] * 4;
            let b = ob + ax.idx1[j] * 4;
            let w0 = ax.w0[j];
            let w1 = ax.w1[j];
            for c in 0..3 {
                wide[wb + j * 3 + c] = w0 * (out[a + c] as f64) + w1 * (out[b + c] as f64);
            }
        }
    }

    let mut se = 0.0f64;
    for r in 0..src_h {
        let a = ay.idx0[r] * src_w * 3;
        let b = ay.idx1[r] * src_w * 3;
        let w0 = ay.w0[r];
        let w1 = ay.w1[r];
        let sb = r * src_w * 4;
        for j in 0..src_w {
            for c in 0..3 {
                let d = w0 * wide[a + j * 3 + c] + w1 * wide[b + j * 3 + c]
                    - (src[sb + j * 4 + c] as f64);
                se += d * d;
            }
        }
    }
    (se / ((src_w * src_h * 3) as f64)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_bilinear_upscaled_pattern_with_low_residual() {
        let (ow, oh) = (16usize, 12usize);
        let (sw, sh) = (32usize, 24usize);
        let mut orig = vec![0u8; ow * oh * 4];
        for r in 0..oh {
            for c in 0..ow {
                let idx = (r * ow + c) * 4;
                orig[idx] = ((c * 17 + r * 7) % 256) as u8;
                orig[idx + 1] = ((c * 5 + r * 23) % 256) as u8;
                orig[idx + 2] = ((c * 11 + r * 13) % 256) as u8;
                orig[idx + 3] = 255;
            }
        }

        // Bilinear upscale orig -> upscaled
        let ax = build_axis(sw, ow, sw, 0).unwrap();
        let ay = build_axis(sh, oh, sh, 0).unwrap();
        let mut wide = vec![0.0f64; oh * sw * 3];
        for r in 0..oh {
            for j in 0..sw {
                for ch in 0..3 {
                    wide[(r * sw + j) * 3 + ch] = ax.w0[j] * orig[(r * ow + ax.idx0[j]) * 4 + ch] as f64
                        + ax.w1[j] * orig[(r * ow + ax.idx1[j]) * 4 + ch] as f64;
                }
            }
        }
        let mut upscaled = vec![0u8; sw * sh * 4];
        for r in 0..sh {
            for j in 0..sw {
                for ch in 0..3 {
                    let v = ay.w0[r] * wide[(ay.idx0[r] * sw + j) * 3 + ch]
                        + ay.w1[r] * wide[(ay.idx1[r] * sw + j) * 3 + ch];
                    upscaled[(r * sw + j) * 4 + ch] = v.round().clamp(0.0, 255.0) as u8;
                }
                upscaled[(r * sw + j) * 4 + 3] = 255;
            }
        }

        let res = unscale_bilinear(&upscaled, sw, sh, ow, oh, 0).expect("solvable");
        assert!(res.residual < UNSCALE_MAX_RESIDUAL, "residual={}", res.residual);
    }
}
