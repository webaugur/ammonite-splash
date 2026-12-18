//! Aspect-preserving placement + bilinear scaling.
use crate::theme::Fit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect { pub x: i32, pub y: i32, pub w: u32, pub h: u32 }

/// Where a sw x sh image lands on a dw x dh screen. Aspect ratio is always preserved.
pub fn fit_rect(sw: u32, sh: u32, dw: u32, dh: u32, fit: Fit, max_fraction: f32, max_scale: Option<f32>) -> Rect {
    let (sw_f, sh_f) = (sw.max(1) as f32, sh.max(1) as f32);
    let (bw, bh) = (dw as f32 * max_fraction, dh as f32 * max_fraction);
    let contain = (bw / sw_f).min(bh / sh_f);
    let mut s = match fit {
        Fit::Contain => contain,
        Fit::Center => contain.min(1.0),
        Fit::Integer => if contain >= 1.0 { contain.floor() } else { contain },
        Fit::Cover => (dw as f32 / sw_f).max(dh as f32 / sh_f),
    };
    if let Some(m) = max_scale {
        let m = if fit == Fit::Integer && m >= 1.0 { m.floor() } else { m };
        if s > m { s = m; }
    }
    let w = ((sw_f * s).round() as u32).max(1);
    let h = ((sh_f * s).round() as u32).max(1);
    Rect { x: (dw as i32 - w as i32) / 2, y: (dh as i32 - h as i32) / 2, w, h }
}

/// Convert straight RGBA to premultiplied RGBA.
pub fn premultiply(rgba: &[u8]) -> Vec<u8> {
    let mut o = rgba.to_vec();
    for p in o.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 255 {
            for c in &mut p[..3] { *c = ((*c as u32 * a + 127) / 255) as u8; }
        }
    }
    o
}

/// Bilinear scale of premultiplied RGBA (8.8 fixed point).
pub fn scale_bilinear(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == dw && sh == dh { return src.to_vec(); }
    let map = |d: u32, s: u32| -> Vec<(usize, usize, u32)> {
        (0..d).map(|i| {
            let f = ((i as f32 + 0.5) * s as f32 / d as f32 - 0.5).max(0.0);
            let i0 = (f.floor() as usize).min(s as usize - 1);
            let i1 = (i0 + 1).min(s as usize - 1);
            let w = (((f - i0 as f32) * 256.0) as u32).min(256);
            (i0, i1, w)
        }).collect()
    };
    let xm = map(dw, sw);
    let ym = map(dh, sh);
    let stride = sw as usize * 4;
    let mut out = vec![0u8; dw as usize * dh as usize * 4];
    for (dy, &(y0, y1, wy)) in ym.iter().enumerate() {
        let r0 = &src[y0 * stride..y0 * stride + stride];
        let r1 = &src[y1 * stride..y1 * stride + stride];
        let orow = &mut out[dy * dw as usize * 4..(dy + 1) * dw as usize * 4];
        for (dx, &(x0, x1, wx)) in xm.iter().enumerate() {
            for c in 0..4 {
                let top = r0[x0 * 4 + c] as u32 * (256 - wx) + r0[x1 * 4 + c] as u32 * wx;
                let bot = r1[x0 * 4 + c] as u32 * (256 - wx) + r1[x1 * 4 + c] as u32 * wx;
                orow[dx * 4 + c] = ((top * (256 - wy) + bot * wy + 32768) >> 16) as u8;
            }
        }
    }
    out
}

/// Composite premultiplied RGBA over an opaque background into XRGB8888 words.
pub fn compose_xrgb(premul: &[u8], bg: [u8; 3]) -> Vec<u32> {
    premul.chunks_exact(4).map(|p| {
        let ia = 255 - p[3] as u32;
        let c = |i: usize| (p[i] as u32 + (bg[i] as u32 * ia + 127) / 255).min(255);
        (c(0) << 16) | (c(1) << 8) | c(2)
    }).collect()
}

pub fn xrgb(c: [u8; 3]) -> u32 { ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32 }

#[cfg(test)]
mod tests {
    use super::*;
    fn aspect_ok(r: Rect, sw: u32, sh: u32) {
        let a = sw as f64 / sh as f64;
        let b = r.w as f64 / r.h as f64;
        // at most one pixel of rounding on either axis
        assert!((a - b).abs() <= a * (1.0 / r.w.min(r.h) as f64) + 1e-9, "aspect {a} vs {b} ({r:?})");
    }
    #[test]
    fn contain_common_screens() {
        for &(dw, dh) in &[(1920, 1080), (2560, 1440), (3840, 2160), (1024, 768), (1366, 768), (800, 1280)] {
            let r = fit_rect(520, 700, dw, dh, Fit::Contain, 0.7, None);
            aspect_ok(r, 520, 700);
            assert!(r.w as f32 <= dw as f32 * 0.7 + 1.0 && r.h as f32 <= dh as f32 * 0.7 + 1.0);
            assert!(r.x >= 0 && r.y >= 0);
            assert!((r.x * 2 + r.w as i32 - dw as i32).abs() <= 1, "centred");
        }
        assert_eq!(fit_rect(520, 700, 1920, 1080, Fit::Contain, 0.7, None).h, 756);
    }
    #[test]
    fn integer_center_cover_and_cap() {
        let r = fit_rect(320, 180, 3840, 2160, Fit::Integer, 1.0, None);
        assert_eq!((r.w, r.h, r.x, r.y), (3840, 2160, 0, 0));
        let r = fit_rect(320, 180, 1920, 1080, Fit::Integer, 0.9, None);
        assert_eq!((r.w, r.h), (1600, 900));
        let r = fit_rect(520, 700, 1024, 768, Fit::Center, 1.0, None);
        assert_eq!(r.h, 700);
        let r = fit_rect(520, 700, 640, 480, Fit::Center, 1.0, None);
        assert_eq!(r.h, 480);
        aspect_ok(r, 520, 700);
        let r = fit_rect(1600, 900, 1024, 768, Fit::Cover, 1.0, None);
        assert!(r.w >= 1024 && r.h >= 768 && r.x <= 0);
        aspect_ok(r, 1600, 900);
        let r = fit_rect(100, 100, 3840, 2160, Fit::Contain, 1.0, Some(2.0));
        assert_eq!((r.w, r.h), (200, 200));
    }
    #[test]
    fn bilinear_identity_and_flat() {
        let src: Vec<u8> = (0..16).map(|i| (i * 10) as u8).collect();
        assert_eq!(scale_bilinear(&src, 2, 2, 2, 2), src);
        let flat = vec![200u8; 3 * 3 * 4];
        let o = scale_bilinear(&flat, 3, 3, 7, 5);
        assert_eq!(o.len(), 7 * 5 * 4);
        assert!(o.iter().all(|&v| v == 200));
    }
    #[test]
    fn compose_alpha() {
        let p = premultiply(&[255, 0, 0, 128, 0, 0, 255, 0]);
        let o = compose_xrgb(&p, [0, 0, 255]);
        assert_eq!(o[1], 0x0000ff);
        let r = (o[0] >> 16) & 255;
        let b = o[0] & 255;
        assert!((127..=129).contains(&r) && (126..=128).contains(&b));
    }
}
