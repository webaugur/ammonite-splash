//! CRT power-off animation ("vertical oscillator collapse") for ammonite-splash --shutdown.
//!
//! Phase 1 (T_VERT): vertical deflection dies: the picture squashes exponentially toward y = h/2 while the
//! piled-up scanlines get brighter and whiter, ending as a BEAM_PX-high white-cyan line with a glow halo.
//! Phase 2 (T_HORIZ): horizontal deflection dies: the line shrinks from full width to a DOT_PX dot.
//! Phase 3 (T_DOT): the phosphor dot's afterglow decays to pure black. From TOTAL on: black.
use crate::output::Canvas;

pub const T_VERT: f32 = 0.24;
pub const T_HORIZ: f32 = 0.16;
pub const T_DOT: f32 = 0.18;
pub const TOTAL: f32 = T_VERT + T_HORIZ + T_DOT;
pub const BEAM_PX: f32 = 3.0;
pub const DOT_PX: f32 = 4.0;
const CORE: [f32; 3] = [236.0, 250.0, 255.0];
const HALO: [f32; 3] = [120.0, 210.0, 255.0];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase { Vertical(f32), Horizontal(f32), Dot(f32), Black }

pub fn phase(t: f32) -> Phase {
    if t < T_VERT { Phase::Vertical((t / T_VERT).max(0.0)) }
    else if t < T_VERT + T_HORIZ { Phase::Horizontal((t - T_VERT) / T_HORIZ) }
    else if t < TOTAL { Phase::Dot((t - T_VERT - T_HORIZ) / T_DOT) }
    else { Phase::Black }
}

/// Picture height in px at progress u of the vertical collapse: exponential in time, h -> BEAM_PX.
pub fn vert_height(u: f32, h: u32) -> f32 {
    let h = h as f32;
    let beam = BEAM_PX.min(h);
    h * (beam / h).powf(u.clamp(0.0, 1.0).powf(1.25))
}
/// Brightness gain of the squashed picture (scanlines piling up).
pub fn vert_gain(u: f32) -> f32 { 1.0 + 3.0 * u * u }
/// How far the picture has bleached toward the white-cyan beam colour.
pub fn vert_white(u: f32) -> f32 { u.clamp(0.0, 1.0).powi(3) }
/// Beam length in px at progress v of the horizontal collapse: w -> DOT_PX.
pub fn horiz_width(v: f32, w: u32) -> f32 {
    let w = w as f32;
    let d = DOT_PX.min(w);
    w * (d / w).powf(v.clamp(0.0, 1.0).powf(1.1))
}
/// Dot afterglow (intensity 1 -> 0, core radius px) at progress p of phase 3.
pub fn dot_glow(p: f32) -> (f32, f32) {
    let p = p.clamp(0.0, 1.0);
    ((1.0 - p).powf(2.2), DOT_PX * 0.5 * (1.0 - 0.6 * p))
}

/// The picture being switched off, with per-column prefix sums so any vertical squash is an exact box filter.
pub struct Picture { pub w: u32, pub h: u32, sums: Vec<[u32; 3]> }

impl Picture {
    pub fn from_xrgb(px: &[u32], w: u32, h: u32) -> Picture {
        let (wu, hu) = (w as usize, h as usize);
        let mut sums = vec![[0u32; 3]; (hu + 1) * wu];
        for y in 0..hu {
            for x in 0..wu {
                let p = px[y * wu + x];
                let prev = sums[y * wu + x];
                sums[(y + 1) * wu + x] = [prev[0] + ((p >> 16) & 255), prev[1] + ((p >> 8) & 255), prev[2] + (p & 255)];
            }
        }
        Picture { w, h, sums }
    }
    /// Mean colour of source rows r0..r1 (r1 > r0) in column x.
    fn avg(&self, x: usize, r0: usize, r1: usize) -> [f32; 3] {
        let w = self.w as usize;
        let (a, b) = (self.sums[r0 * w + x], self.sums[r1 * w + x]);
        let n = (r1 - r0) as f32;
        [(b[0] - a[0]) as f32 / n, (b[1] - a[1]) as f32 / n, (b[2] - a[2]) as f32 / n]
    }
}

/// True when a captured screen is (nearly) all black, e.g. the fbdev console after the compositor exited.
pub fn mostly_black(px: &[u32]) -> bool {
    let (mut n, mut sum) = (0u64, 0u64);
    for p in px.iter().step_by(7) { sum += (((p >> 16) & 255) + ((p >> 8) & 255) + (p & 255)) as u64; n += 1; }
    n == 0 || sum / (3 * n) < 6
}

fn pack(c: [f32; 3]) -> u32 {
    let q = |v: f32| v.clamp(0.0, 255.0).round() as u32;
    (q(c[0]) << 16) | (q(c[1]) << 8) | q(c[2])
}
fn add(px: &mut u32, c: [f32; 3], k: f32) {
    if k <= 0.0 { return; }
    let p = *px;
    *px = pack([((p >> 16) & 255) as f32 + c[0] * k, ((p >> 8) & 255) as f32 + c[1] * k, (p & 255) as f32 + c[2] * k]);
}

/// Frames at fps that cover the animation; the last one is pure black.
pub fn frame_count(fps: u32) -> usize { (TOTAL * fps as f32).ceil() as usize + 1 }

/// A glowing capsule centred at (cx, cy): core of radius rc around a horizontal segment of half length hl,
/// brighter in the middle, with a gaussian halo.
fn capsule(c: &mut Canvas, cx: f32, cy: f32, hl: f32, rc: f32, inten: f32, w: u32, h: u32) {
    let sigma = 7.0;
    let reach = rc + 3.0 * sigma;
    let x0 = (cx - hl - reach).floor().max(0.0) as usize;
    let x1 = ((cx + hl + reach).ceil().max(0.0) as usize).min(w as usize);
    let y0 = (cy - reach).floor().max(0.0) as usize;
    let y1 = ((cy + reach).ceil().max(0.0) as usize).min(h as usize);
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let ax = (px - cx).abs();
            let dx = (ax - hl).max(0.0);
            let dy = (py - cy).abs();
            let d = (dx * dx + dy * dy).sqrt();
            let taper = if hl > 1.0 { 1.0 - 0.35 * (ax / hl).min(1.0).powi(4) } else { 1.0 };
            let core = (rc + 0.5 - d).clamp(0.0, 1.0);
            let halo = 0.5 * (-((d - rc).max(0.0) / sigma).powi(2)).exp();
            let p = &mut c.pixels[y * c.stride + x];
            add(p, CORE, core * taper * inten);
            add(p, HALO, halo * inten * (1.0 - core));
        }
    }
}

/// Draw the animation at t seconds into c (expected to be pic.w x pic.h).
pub fn render(pic: &Picture, t: f32, c: &mut Canvas) {
    c.fill(0);
    let (w, h) = (c.w.min(pic.w), c.h.min(pic.h));
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    match phase(t) {
        Phase::Vertical(u) => {
            let hh = vert_height(u, pic.h);
            let (top, bot) = (cy - hh / 2.0, cy + hh / 2.0);
            let (g, wm) = (vert_gain(u), vert_white(u));
            let (sigma, halo) = (2.0 + 10.0 * u, 0.55 * u * u);
            for y in 0..h as usize {
                let (y0, y1) = (y as f32, y as f32 + 1.0);
                let row = &mut c.pixels[y * c.stride..y * c.stride + w as usize];
                let (a, b) = (y0.max(top), y1.min(bot));
                let mut cov = 0.0;
                if b > a {
                    cov = b - a;
                    let s0 = ((a - top) / hh * pic.h as f32).floor().max(0.0) as usize;
                    let s1 = (((b - top) / hh * pic.h as f32).ceil() as usize).clamp(s0 + 1, pic.h as usize);
                    let s0 = s0.min(s1 - 1);
                    for (x, px) in row.iter_mut().enumerate() {
                        let m = pic.avg(x, s0, s1);
                        let col = [m[0] * g * (1.0 - wm) + CORE[0] * wm, m[1] * g * (1.0 - wm) + CORE[1] * wm, m[2] * g * (1.0 - wm) + CORE[2] * wm];
                        *px = pack([col[0] * cov, col[1] * cov, col[2] * cov]);
                    }
                }
                if cov < 1.0 && halo > 0.0 {
                    let mid = y0 + 0.5;
                    let d = if mid < top { top - mid } else if mid > bot { mid - bot } else { 0.0 };
                    let k = halo * (1.0 - cov) * (-(d / sigma).powi(2)).exp();
                    if k > 0.003 { for px in row.iter_mut() { add(px, HALO, k); } }
                }
            }
        }
        Phase::Horizontal(v) => capsule(c, cx, cy, horiz_width(v, pic.w) / 2.0, BEAM_PX / 2.0, 1.0, w, h),
        Phase::Dot(p) => { let (i, r) = dot_glow(p); capsule(c, cx, cy, 0.0, r, i, w, h) }
        Phase::Black => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pic(w: u32, h: u32) -> (Picture, Vec<u32>) {
        let px: Vec<u32> = (0..w * h).map(|i| { let (x, y) = (i % w, i / w); ((x * 3) << 16) | ((y * 5) << 8) | 40 }).collect();
        (Picture::from_xrgb(&px, w, h), px)
    }
    fn draw(p: &Picture, t: f32) -> Vec<u32> {
        let mut buf = vec![0u32; (p.w * p.h) as usize];
        render(p, t, &mut Canvas { w: p.w, h: p.h, stride: p.w as usize, pixels: &mut buf });
        buf
    }
    fn lum(p: u32) -> u32 { ((p >> 16) & 255) + ((p >> 8) & 255) + (p & 255) }
    #[test]
    fn phase_timeline() {
        assert!((TOTAL - 0.58).abs() < 1e-6);
        assert_eq!(phase(0.0), Phase::Vertical(0.0));
        assert!(matches!(phase(0.12), Phase::Vertical(u) if (u - 0.5).abs() < 1e-4));
        assert!(matches!(phase(0.25), Phase::Horizontal(_)));
        assert!(matches!(phase(0.41), Phase::Dot(_)));
        assert_eq!(phase(0.58), Phase::Black);
        assert_eq!(phase(5.0), Phase::Black);
        assert_eq!(frame_count(60), 36);
    }
    #[test]
    fn vertical_squash_is_exponential_and_monotonic() {
        assert!((vert_height(0.0, 768) - 768.0).abs() < 1e-3);
        assert!((vert_height(1.0, 768) - BEAM_PX).abs() < 1e-3);
        let mut last = f32::MAX;
        for i in 0..=20 { let v = vert_height(i as f32 / 20.0, 768); assert!(v < last); last = v; }
        assert!(vert_gain(1.0) > vert_gain(0.5) && vert_gain(0.0) == 1.0);
        assert!((horiz_width(0.0, 1366) - 1366.0).abs() < 1e-2 && (horiz_width(1.0, 1366) - DOT_PX).abs() < 1e-3);
        assert!(horiz_width(0.5, 1366) < 1366.0 && horiz_width(0.5, 1366) > DOT_PX);
    }
    #[test]
    fn first_frame_is_the_picture() {
        let (p, px) = pic(64, 36);
        let out = draw(&p, 0.0);
        for (a, b) in out.iter().zip(&px) {
            for s in [0, 8, 16] { assert!((((a >> s) & 255) as i32 - ((b >> s) & 255) as i32).abs() <= 1, "{a:06x} vs {b:06x}"); }
        }
    }
    #[test]
    fn squashed_picture_becomes_a_bright_beam() {
        let (p, px) = pic(64, 200);
        let out = draw(&p, T_VERT * 0.97);
        let max_src = px.iter().map(|&x| lum(x)).max().unwrap();
        let mid = out[100 * 64 + 32];
        assert!(lum(mid) > max_src && lum(mid) > 600, "beam {mid:06x}");
        assert_eq!(out[0], 0, "far rows stay black");
    }
    #[test]
    fn horizontal_collapse_and_dot_decay() {
        let (p, _) = pic(200, 100);
        let a = draw(&p, T_VERT + 0.01);
        assert!(lum(a[50 * 200 + 100]) > 700 && lum(a[50 * 200 + 30]) > 300, "nearly full-width line");
        let b = draw(&p, T_VERT + T_HORIZ * 0.9);
        assert!(lum(b[50 * 200 + 100]) > 700 && lum(b[50 * 200 + 5]) < 30, "line has shrunk");
        let d0 = draw(&p, T_VERT + T_HORIZ + 0.001);
        let d1 = draw(&p, TOTAL - 0.005);
        assert!(lum(d0[50 * 200 + 100]) > 600 && lum(d1[50 * 200 + 100]) < 30, "afterglow decays");
        assert_eq!(b[0], 0);
    }
    #[test]
    fn ends_pure_black() {
        let (p, _) = pic(64, 36);
        assert!(draw(&p, TOTAL).iter().all(|&x| x == 0));
        assert!(draw(&p, (frame_count(60) - 1) as f32 / 60.0).iter().all(|&x| x == 0));
        assert!(mostly_black(&vec![0x020202; 100]) && !mostly_black(&vec![0x808080; 100]));
    }
}
