//! Coverage masks and float RGBA planes for effects drawn on the CPU (blur,
//! shadows). They are redone on every frame while a shape is being edited.
//! Planes are premultiplied, `w * h` values each.

pub type Planes = [Vec<f32>; 4];

/// What to paint a mask with.
pub enum Fill<'a> {
    /// Premultiplied colour.
    Flat([f32; 4]),
    Image(Image<'a>),
    /// Premultiplied colour for a pixel (x, y).
    With(&'a (dyn Fn(usize, usize) -> [f32; 4] + Sync)),
}

pub struct Image<'a> {
    /// Premultiplied RGBA8.
    pub px: &'a [u8],
    pub w: usize,
    pub h: usize,
    /// Pixel position to image position (0..1 across the image): `x' = m0·x
    /// + m2·y + m4`, `y' = m1·x + m3·y + m5`.
    pub to_uv: [f64; 6],
    pub tiled: bool,
    pub opacity: f32,
}

impl Image<'_> {
    /// Bilinear sample; nothing outside an image that isn't tiled.
    fn at(&self, x: usize, y: usize) -> [f32; 4] {
        let (x, y, m) = (x as f64 + 0.5, y as f64 + 0.5, &self.to_uv);
        let (mut u, mut v) = (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        if self.tiled {
            (u, v) = (u - u.floor(), v - v.floor());
        } else if !((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)) {
            return [0.0; 4];
        }
        let (u, v) = (u * self.w as f64 - 0.5, v * self.h as f64 - 0.5);
        let (x0, y0) = (u.floor(), v.floor());
        let (fx, fy) = ((u - x0) as f32, (v - y0) as f32);
        let side = |i: f64, n: usize| if self.tiled { (i as isize).rem_euclid(n as isize) as usize } else { (i.max(0.0) as usize).min(n - 1) };
        let (xa, xb) = (side(x0, self.w), side(x0 + 1.0, self.w));
        let (ya, yb) = (side(y0, self.h), side(y0 + 1.0, self.h));
        let mut out = [0.0; 4];
        for (x, y, k) in [(xa, ya, (1.0 - fx) * (1.0 - fy)), (xb, ya, fx * (1.0 - fy)), (xa, yb, (1.0 - fx) * fy), (xb, yb, fx * fy)] {
            let p = &self.px[(y * self.w + x) * 4..][..4];
            for ch in 0..4 {
                out[ch] += p[ch] as f32 * k;
            }
        }
        out.map(|c| c * self.opacity / 255.0)
    }
}

pub fn planes(w: usize, h: usize) -> Planes {
    std::array::from_fn(|_| vec![0.0; w * h])
}

/// Rows per thread (all of them when the work is small).
fn band(w: usize, h: usize) -> usize {
    let threads = if w * h < 1 << 15 { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) };
    h.div_ceil(threads).max(1)
}

/// Set the pixels covered by triangles to 1. A vertex `v` is at pixel
/// `(v - origin) * scale`.
pub fn triangles(mask: &mut [f32], w: usize, h: usize, origin: [f64; 2], scale: f64, verts: &[[f32; 2]], indices: &[u32]) {
    if mask.is_empty() || indices.is_empty() {
        return;
    }
    let px: Vec<(f64, f64)> = verts.iter().map(|v| ((v[0] as f64 - origin[0]) * scale, (v[1] as f64 - origin[1]) * scale)).collect();
    let rows = band(w, h);
    let draw = |top: usize, out: &mut [f32]| {
        let bottom = top + out.len() / w;
        for t in indices.as_chunks::<3>().0 {
            let [a, b, c] = t.map(|i| px[i as usize]);
            let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
            if area.abs() < 1e-12 {
                continue;
            }
            let y0 = (a.1.min(b.1).min(c.1).floor().max(0.0) as usize).max(top);
            let y1 = (a.1.max(b.1).max(c.1).ceil() as usize).min(bottom);
            let x0 = a.0.min(b.0).min(c.0).floor().max(0.0) as usize;
            let x1 = (a.0.max(b.0).max(c.0).ceil() as usize).min(w);
            let edge = |p: (f64, f64), q: (f64, f64), x: f64, y: f64| ((q.0 - p.0) * (y - p.1) - (q.1 - p.1) * (x - p.0)) * area.signum();
            for y in y0..y1 {
                let py = y as f64 + 0.5;
                for x in x0..x1 {
                    let px = x as f64 + 0.5;
                    if edge(a, b, px, py) >= 0.0 && edge(b, c, px, py) >= 0.0 && edge(c, a, px, py) >= 0.0 {
                        out[(y - top) * w + x] = 1.0;
                    }
                }
            }
        }
    };
    if rows >= h {
        return draw(0, mask);
    }
    std::thread::scope(|s| {
        for (b, out) in mask.chunks_mut(rows * w).enumerate() {
            let draw = &draw;
            s.spawn(move || draw(b * rows, out));
        }
    });
}

/// Paint `fill` over the planes where the mask is set.
pub fn paint(planes: &mut Planes, mask: &[f32], w: usize, h: usize, fill: &Fill) {
    if mask.is_empty() {
        return;
    }
    let rows = band(w, h);
    let [r, g, b, a] = planes;
    let n = rows * w;
    std::thread::scope(|s| {
        let bands = r.chunks_mut(n).zip(g.chunks_mut(n)).zip(b.chunks_mut(n)).zip(a.chunks_mut(n)).zip(mask.chunks(n));
        for (band, ((((r, g), b), a), mask)) in bands.enumerate() {
            let mut work = move || {
                for i in 0..mask.len() {
                    if mask[i] <= 0.0 {
                        continue;
                    }
                    let (x, y) = (i % w, band * rows + i / w);
                    let c = match fill {
                        Fill::Flat(c) => *c,
                        Fill::Image(img) => img.at(x, y),
                        Fill::With(f) => f(x, y),
                    };
                    let inv = 1.0 - c[3];
                    r[i] = c[0] + r[i] * inv;
                    g[i] = c[1] + g[i] * inv;
                    b[i] = c[2] + b[i] * inv;
                    a[i] = c[3] + a[i] * inv;
                }
            };
            if rows >= h { work() } else { drop(s.spawn(work)) }
        }
    });
}

/// Put `top` over `planes`.
pub fn over(planes: &mut Planes, top: &Planes) {
    let [.., alpha] = top;
    for (dst, src) in planes.iter_mut().zip(top) {
        for ((d, s), a) in dst.iter_mut().zip(src).zip(alpha) {
            *d = s + *d * (1.0 - a);
        }
    }
}

/// Blur all four planes, in parallel.
pub fn blur_planes(planes: &mut Planes, w: usize, h: usize, sigma: f64) {
    std::thread::scope(|s| {
        for p in planes {
            s.spawn(move || gaussian_blur(p, w, h, sigma));
        }
    });
}

/// Blur the colours but keep the alpha. `spread`: also continue colour and
/// alpha a little past the covered pixels, for sampling up to the edge.
pub fn blur_colour(planes: &mut Planes, w: usize, h: usize, sigma: f64, spread: bool) {
    let alpha = planes[3].clone();
    let mut cover: Vec<f32> = alpha.iter().map(|a| if *a > 0.0 { 1.0 } else { 0.0 }).collect();
    // At least a pixel of spread, also when the blur itself is tiny.
    let sigma = if spread { sigma.max(0.6) } else { sigma };
    if spread {
        gaussian_blur(&mut cover, w, h, sigma);
    }
    blur_planes(planes, w, h, sigma);
    let [r, g, b, a] = planes;
    for i in 0..alpha.len() {
        let want = match alpha[i] {
            v if v > 0.0 => v,
            _ if spread && cover[i] > 1e-4 => a[i] / cover[i],
            _ => 0.0,
        };
        let k = if a[i] > 1e-6 { want / a[i] } else { 0.0 };
        (r[i], g[i], b[i], a[i]) = (r[i] * k, g[i] * k, b[i] * k, want);
    }
}

/// Approximate a Gaussian blur with three box blurs (in place).
pub fn gaussian_blur(mask: &mut [f32], w: usize, h: usize, sigma: f64) {
    if sigma < 0.3 || mask.is_empty() {
        return;
    }
    // Box sizes per "Fast Almost-Gaussian Filtering" (Kovesi).
    let n = 3.0;
    let wi = ((12.0 * sigma * sigma / n) + 1.0).sqrt().floor();
    let wl = if (wi as i64) % 2 == 0 { wi - 1.0 } else { wi };
    let wu = wl + 2.0;
    let m = ((12.0 * sigma * sigma - n * wl * wl - 4.0 * n * wl - 3.0 * n) / (-4.0 * wl - 4.0)).round();
    let mut tmp = vec![0.0f32; mask.len()];
    for i in 0..3 {
        let size = if (i as f64) < m { wl } else { wu };
        let r = ((size - 1.0) / 2.0).max(0.0) as usize;
        if r == 0 {
            continue;
        }
        box_rows(mask, &mut tmp, w, r);
        box_columns(&tmp, mask, w, h, r);
    }
}

// Both passes take everything outside the mask as zero.

fn box_rows(src: &[f32], dst: &mut [f32], w: usize, r: usize) {
    let norm = 1.0 / (2 * r + 1) as f32;
    for (src, dst) in src.chunks_exact(w).zip(dst.chunks_exact_mut(w)) {
        let mut acc: f32 = src[..=r.min(w - 1)].iter().sum();
        for i in 0..w {
            dst[i] = acc * norm;
            if i + r + 1 < w {
                acc += src[i + r + 1];
            }
            if i >= r {
                acc -= src[i - r];
            }
        }
    }
}

/// Whole rows at a time: going down each column would miss the cache.
fn box_columns(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let norm = 1.0 / (2 * r + 1) as f32;
    let mut acc = vec![0.0f32; w];
    for row in src.chunks_exact(w).take(r + 1) {
        acc.iter_mut().zip(row).for_each(|(a, v)| *a += v);
    }
    for (y, out) in dst.chunks_exact_mut(w).enumerate() {
        out.iter_mut().zip(&acc).for_each(|(o, a)| *o = a * norm);
        if y + r + 1 < h {
            acc.iter_mut().zip(&src[(y + r + 1) * w..]).for_each(|(a, v)| *a += v);
        }
        if y >= r {
            acc.iter_mut().zip(&src[(y - r) * w..]).for_each(|(a, v)| *a -= v);
        }
    }
}

/// Planes to RGBA8 (still premultiplied).
pub fn to_rgba8(planes: &Planes) -> Vec<u8> {
    let [r, g, b, a] = planes;
    let px = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut out = vec![0u8; r.len() * 4];
    for (i, p) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *p = [px(r[i]), px(g[i]), px(b[i]), px(a[i])];
    }
    out
}

/// A mask as white with that alpha (premultiplied RGBA8).
pub fn mask_to_rgba8(mask: &[f32]) -> Vec<u8> {
    let mut out = vec![0u8; mask.len() * 4];
    for (p, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(mask) {
        *p = [(v.clamp(0.0, 1.0) * 255.0).round() as u8; 4];
    }
    out
}

/// How strongly an inner shadow darkens each pixel: the blurred outside of
/// `cover`, shifted by (dx, dy), times `alpha`.
pub fn inner_shadow(cover: &[f32], w: usize, h: usize, sigma: f64, [dx, dy]: [isize; 2], alpha: f32) -> Vec<f32> {
    let mut out: Vec<f32> = cover.iter().map(|a| 1.0 - a.clamp(0.0, 1.0)).collect();
    gaussian_blur(&mut out, w, h, sigma);
    let mut k = vec![alpha; w * h];
    for y in 0..h as isize {
        let sy = y - dy;
        if sy < 0 || sy >= h as isize {
            continue;
        }
        for x in dx.max(0)..(w as isize + dx).min(w as isize) {
            k[y as usize * w + x as usize] = out[sy as usize * w + (x - dx) as usize].clamp(0.0, 1.0) * alpha;
        }
    }
    k
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_and_small_rasters_agree() {
        // Same square at a size drawn by one thread and by several.
        for n in [100usize, 400] {
            let k = n as f64 / 100.0;
            let mut m = vec![0.0; n * n];
            triangles(&mut m, n, n, [0.0, 0.0], k, &[[25.0, 25.0], [75.0, 25.0], [75.0, 75.0], [25.0, 75.0]], &[0, 1, 2, 0, 2, 3]);
            assert_eq!(m.iter().sum::<f32>(), (n * n / 4) as f32);
            let mut p = planes(n, n);
            paint(&mut p, &m, n, n, &Fill::With(&|x, y| if y < n / 2 { [1.0, 0.0, 0.0, 1.0] } else { [0.0, x as f32 / n as f32, 0.0, 1.0] }));
            let px = |x: usize, y: usize| {
                let i = y * n / 100 * n + x * n / 100;
                [p[0][i], p[1][i], p[2][i], p[3][i]]
            };
            assert_eq!(px(50, 40), [1.0, 0.0, 0.0, 1.0]);
            assert_eq!(px(50, 60), [0.0, 0.5, 0.0, 1.0]);
            assert_eq!(px(10, 50), [0.0; 4]);
        }
    }

    #[test]
    fn images_are_sampled_and_stop_at_their_edges() {
        // Red and blue halves over the middle 50 px of 100.
        let img = [255u8, 0, 0, 255, 0, 0, 255, 255];
        let at = |tiled| {
            let mut p = planes(100, 1);
            paint(&mut p, &[1.0; 100], 100, 1, &Fill::Image(Image { px: &img, w: 2, h: 1, to_uv: [0.02, 0.0, 0.0, 1.0, -0.5, 0.0], tiled, opacity: 0.5 }));
            move |x: usize| [p[0][x], p[2][x], p[3][x]]
        };
        let one = at(false);
        assert_eq!((one(10), one(90)), ([0.0; 3], [0.0; 3]));
        assert_eq!((one(27), one(72)), ([0.5, 0.0, 0.5], [0.0, 0.5, 0.5]));
        assert!(at(true)(10)[2] > 0.49);
    }
}
