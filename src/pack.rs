//! .amsa packed animation: one file, read with a single sequential read into RAM.
//!
//! Layout (all integers little-endian):
//!   header  28 bytes: b"AMSA\x02\0\0\0", width u32, height u32, frame count u32, key interval u32, flags u32
//!           flags bit 0 = opaque (every alpha is 255: literals carry RGB only)
//!   index   12 bytes per frame: data offset u32, data length u32, codec u8, kind u8, 0u16
//!   data    one blob per frame
//! A frame is coded against a reference: the previous frame (delta) or opaque black / all-zero
//! (key frame). Tokens are (skip-run varint, literal-count varint, literals...): skipped pixels
//! keep the reference value; literal pixels are stored as per-channel differences from the pixel
//! to their left in the frame being decoded (smooth gradients become small numbers). The token
//! stream is then deflated (codec 1) when that is smaller. Optional encoder-side denoise keeps
//! video compression noise from showing up as change. Decoding is a single pass per frame.
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;

pub const MAGIC: [u8; 8] = *b"AMSA\x02\0\0\0";
const HDR: usize = 28;
const ENTRY: usize = 12;
pub const CODEC_RAW: u8 = 0;
pub const CODEC_DEFLATE: u8 = 1;
pub const KIND_KEY: u8 = 0;
pub const KIND_DELTA: u8 = 1;
pub const FLAG_OPAQUE: u32 = 1;
const OPAQUE_BLACK: u32 = 0xff00_0000;
/// 0.1.13: keep a decoded checkpoint every this many frames (backward seeks in the ping-pong loop).
pub const CKPT_STRIDE: usize = 6;

#[derive(Debug, Clone, Copy)]
struct Entry { off: u32, len: u32, codec: u8, kind: u8 }

/// A packed animation held entirely in memory.
pub struct Packed {
    pub w: u32,
    pub h: u32,
    pub keyint: u32,
    pub flags: u32,
    data: Vec<u8>,
    index: Vec<Entry>,
    /// Last decoded frame (index, RGBA words) so sequential playback only applies one delta.
    state: Mutex<(Option<usize>, Vec<u32>)>,
    /// 0.1.13: decoded frames kept every CKPT_STRIDE frames (deflated RGBA words), filled as frames are
    /// decoded going forward. A backward seek (the ping-pong wait loop of 0.1.12 runs hundreds of frames
    /// backwards) restarts from the nearest checkpoint instead of the key frame up to 100 frames back.
    checkpoints: Mutex<std::collections::HashMap<usize, Vec<u8>>>,
}

impl std::fmt::Debug for Packed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Packed({}x{}, {} frames, {} bytes)", self.w, self.h, self.index.len(), self.data.len())
    }
}

fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }

fn put_varint(out: &mut Vec<u8>, mut v: usize) {
    while v >= 0x80 { out.push((v as u8) | 0x80); v >>= 7; }
    out.push(v as u8);
}
fn get_varint(b: &[u8], pos: &mut usize) -> Result<usize, String> {
    let mut v = 0usize;
    let mut shift = 0;
    loop {
        let byte = *b.get(*pos).ok_or("truncated varint")?;
        *pos += 1;
        v |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 { return Ok(v); }
        shift += 7;
        if shift > 35 { return Err("bad varint".into()); }
    }
}

/// Per-byte wrapping difference a - b of two RGBA words.
#[inline] fn sub_bytes(a: u32, b: u32) -> [u8; 4] {
    let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
    [a[0].wrapping_sub(b[0]), a[1].wrapping_sub(b[1]), a[2].wrapping_sub(b[2]), a[3].wrapping_sub(b[3])]
}
#[inline] fn add_bytes(b: u32, d: [u8; 4]) -> u32 {
    let b = b.to_le_bytes();
    u32::from_le_bytes([b[0].wrapping_add(d[0]), b[1].wrapping_add(d[1]), b[2].wrapping_add(d[2]), b[3].wrapping_add(d[3])])
}

/// The reference a key frame is coded against.
pub fn key_reference(opaque: bool) -> u32 { if opaque { OPAQUE_BLACK } else { 0 } }

/// Code cur against reference (None = key frame: constant opaque black / zero).
pub fn encode_frame(cur: &[u32], reference: Option<&[u32]>, opaque: bool) -> Vec<u8> {
    let kref = key_reference(opaque);
    let same = |i: usize| cur[i] == reference.map_or(kref, |r| r[i]);
    let n = cur.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let z0 = i;
        while i < n && same(i) { i += 1; }
        let skips = i - z0;
        let l0 = i;
        // A literal run ends at the first run of >= 4 unchanged pixels (shorter gaps stay literal).
        while i < n {
            if same(i) {
                let mut j = i;
                while j < n && j < i + 4 && same(j) { j += 1; }
                if j - i >= 4 || j == n { break; }
                i = j;
            } else { i += 1; }
        }
        put_varint(&mut out, skips);
        put_varint(&mut out, i - l0);
        for k in l0..i {
            let left = if k == 0 { kref } else { cur[k - 1] };
            let d = sub_bytes(cur[k], left);
            out.extend_from_slice(if opaque { &d[..3] } else { &d[..] });
        }
    }
    out
}

/// Apply a coded frame onto buf (which holds the reference) in place.
pub fn apply_frame(blob: &[u8], buf: &mut [u32], opaque: bool) -> Result<(), String> {
    let bpp = if opaque { 3 } else { 4 };
    let kref = key_reference(opaque);
    let mut pos = 0;
    let mut i = 0;
    while pos < blob.len() {
        i += get_varint(blob, &mut pos)?;
        let lits = get_varint(blob, &mut pos)?;
        if i + lits > buf.len() || pos + lits * bpp > blob.len() { return Err("frame data overruns the image".into()); }
        let mut left = if i == 0 { kref } else { buf[i - 1] };
        for s in blob[pos..pos + lits * bpp].chunks_exact(bpp) {
            let d = if opaque { [s[0], s[1], s[2], 0] } else { [s[0], s[1], s[2], s[3]] };
            left = add_bytes(left, d);
            buf[i] = left;
            i += 1;
        }
        pos += lits * bpp;
    }
    if i > buf.len() { return Err("frame data overruns the image".into()); }
    Ok(())
}

pub fn rgba_to_words(rgba: &[u8]) -> Vec<u32> {
    rgba.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]])).collect()
}
pub fn words_to_rgba(w: &[u32]) -> Vec<u8> {
    let mut o = Vec::with_capacity(w.len() * 4);
    for v in w { o.extend_from_slice(&v.to_le_bytes()); }
    o
}

/// Largest per-channel difference between two RGBA words.
pub fn max_channel_diff(a: u32, b: u32) -> u8 {
    let mut m = 0u8;
    for s in [0, 8, 16, 24] { m = m.max(((a >> s) as u8).abs_diff((b >> s) as u8)); }
    m
}

/// Denoise video-sourced frames with a bounded error (<= t per channel): near-black pixels become
/// pure black, and pixels within t of what the decoder already shows keep that value, so
/// compression noise no longer shows up as change.
/// q > 0 also rounds colour channels to multiples of 2^q (error <= 2^(q-1)), which makes the
/// left-neighbour differences far more compressible.
pub fn denoise(cur: &mut [u32], reference: Option<&[u32]>, t: u8, q: u8) { denoise_opts(cur, reference, t, q, true) }

/// denoise() with the near-black snap switchable: a dark landscape behind the animation has plenty of
/// legitimate pixels below the threshold, which must keep their colour.
pub fn denoise_opts(cur: &mut [u32], reference: Option<&[u32]>, t: u8, q: u8, snap_black: bool) {
    if t == 0 && q == 0 { return; }
    let step = 1u32 << q.min(7);
    let quant = |c: u32| -> u32 {
        if q == 0 { return c; }
        let mut b = c.to_le_bytes();
        for x in &mut b[..3] { *x = (((*x as u32 + step / 2) / step) * step).min(255 / step * step) as u8; }
        u32::from_le_bytes(b)
    };
    for (i, px) in cur.iter_mut().enumerate() {
        let c = *px;
        let rgb_max = (c as u8).max((c >> 8) as u8).max((c >> 16) as u8);
        let mut v = if snap_black && rgb_max <= t { c & 0xff00_0000 } else { quant(c) };
        if let Some(r) = reference { if max_channel_diff(c, r[i]) <= t { v = r[i]; } }
        *px = v;
    }
}

/// Encoder: feed RGBA8 frames in order, then finish() to get the file bytes.
pub struct Encoder { /// Also start a keyframe at this frame index (the loop_from frame).
    pub force_key: Option<u32>,
    /// Keep near-black pixels instead of snapping them to black, and store keyframes losslessly (themes
    /// with a dark picture behind the animation).
    pub keep_dark: bool, w: u32, h: u32, keyint: u32, deflate: bool, threshold: u8, pub quant_bits: u8, opaque: bool, prev: Option<Vec<u32>>, entries: Vec<Entry>, blob: Vec<u8> }

impl Encoder {
    pub fn new(w: u32, h: u32, keyint: u32, deflate: bool) -> Encoder { Encoder::with_options(w, h, keyint, deflate, 0, false) }
    /// threshold > 0 enables denoise() (lossy, max error per channel = threshold);
    /// opaque drops alpha (every frame must be fully opaque).
    pub fn with_options(w: u32, h: u32, keyint: u32, deflate: bool, threshold: u8, opaque: bool) -> Encoder {
        Encoder { force_key: None, keep_dark: false, w, h, keyint: keyint.max(1), deflate, threshold, quant_bits: 0, opaque, prev: None, entries: Vec::new(), blob: Vec::new() }
    }
    pub fn push(&mut self, rgba: &[u8]) -> Result<(), String> {
        let need = self.w as usize * self.h as usize * 4;
        if rgba.len() != need { return Err(format!("frame {} is {} bytes, want {need}", self.entries.len(), rgba.len())); }
        if self.opaque && rgba.chunks_exact(4).any(|p| p[3] != 255) { return Err(format!("frame {} is not fully opaque", self.entries.len())); }
        let mut cur = rgba_to_words(rgba);
        let key = self.entries.len() as u32 % self.keyint == 0 || self.force_key == Some(self.entries.len() as u32);
        let reference = if key { None } else { self.prev.as_deref() };
        if self.keep_dark && key { /* lossless keyframe: the picture behind the animation stays exact */ }
        else { denoise_opts(&mut cur, reference, self.threshold, self.quant_bits, !self.keep_dark); }
        let raw = encode_frame(&cur, reference, self.opaque);
        let (codec, bytes) = if self.deflate {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
            z.write_all(&raw).map_err(|e| e.to_string())?;
            let d = z.finish().map_err(|e| e.to_string())?;
            if d.len() < raw.len() { (CODEC_DEFLATE, d) } else { (CODEC_RAW, raw) }
        } else { (CODEC_RAW, raw) };
        self.entries.push(Entry { off: self.blob.len() as u32, len: bytes.len() as u32, codec, kind: if key { KIND_KEY } else { KIND_DELTA } });
        self.blob.extend_from_slice(&bytes);
        self.prev = Some(cur);
        Ok(())
    }
    pub fn finish(self) -> Vec<u8> {
        let mut o = Vec::with_capacity(HDR + self.entries.len() * ENTRY + self.blob.len());
        o.extend_from_slice(&MAGIC);
        let flags = if self.opaque { FLAG_OPAQUE } else { 0 };
        for v in [self.w, self.h, self.entries.len() as u32, self.keyint, flags] { o.extend_from_slice(&v.to_le_bytes()); }
        for e in &self.entries {
            o.extend_from_slice(&e.off.to_le_bytes());
            o.extend_from_slice(&e.len.to_le_bytes());
            o.extend_from_slice(&[e.codec, e.kind, 0, 0]);
        }
        o.extend_from_slice(&self.blob);
        o
    }
}

impl Packed {
    /// Read the whole file with one sequential read.
    pub fn read(path: &Path) -> Result<Packed, String> {
        let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = f.metadata().map(|m| m.len() as usize).unwrap_or(0);
        let mut data = Vec::with_capacity(len);
        f.read_to_end(&mut data).map_err(|e| format!("{}: {e}", path.display()))?;
        Packed::parse(data).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(mut data: Vec<u8>) -> Result<Packed, String> {
        if data.len() < HDR || data[..8] != MAGIC { return Err("not an .amsa v2 packed animation".into()); }
        let (w, h, n, keyint, flags) = (rd32(&data, 8), rd32(&data, 12), rd32(&data, 16) as usize, rd32(&data, 20), rd32(&data, 24));
        if w == 0 || h == 0 || w > 16384 || h > 16384 { return Err(format!("bad size {w}x{h}")); }
        if n == 0 || keyint == 0 { return Err("no frames".into()); }
        if flags & !FLAG_OPAQUE != 0 { return Err(format!("unknown flags {flags:#x}")); }
        let base = HDR + n * ENTRY;
        if data.len() < base { return Err("truncated index".into()); }
        let mut index = Vec::with_capacity(n);
        for i in 0..n {
            let o = HDR + i * ENTRY;
            let e = Entry { off: rd32(&data, o), len: rd32(&data, o + 4), codec: data[o + 8], kind: data[o + 9] };
            if base + e.off as usize + e.len as usize > data.len() { return Err(format!("frame {i} data truncated")); }
            if e.codec > CODEC_DEFLATE || e.kind > KIND_DELTA || (i == 0 && e.kind != KIND_KEY) {
                return Err(format!("frame {i}: unknown codec/kind"));
            }
            index.push(e);
        }
        data.drain(..base);
        Ok(Packed { w, h, keyint, flags, data, index, state: Mutex::new((None, Vec::new())), checkpoints: Mutex::new(std::collections::HashMap::new()) })
    }

    pub fn len(&self) -> usize { self.index.len() }
    pub fn is_empty(&self) -> bool { self.index.is_empty() }
    /// Bytes of frame data held in RAM.
    pub fn data_len(&self) -> usize { self.data.len() }
    fn opaque(&self) -> bool { self.flags & FLAG_OPAQUE != 0 }

    fn apply(&self, i: usize, buf: &mut [u32], scratch: &mut Vec<u8>) -> Result<(), String> {
        let e = self.index[i];
        let raw = &self.data[e.off as usize..(e.off + e.len) as usize];
        if e.kind == KIND_KEY { buf.fill(key_reference(self.opaque())); }
        let blob: &[u8] = if e.codec == CODEC_DEFLATE {
            scratch.clear();
            flate2::read::ZlibDecoder::new(raw).read_to_end(scratch).map_err(|e| format!("frame {i}: {e}"))?;
            scratch
        } else { raw };
        apply_frame(blob, buf, self.opaque()).map_err(|e| format!("frame {i}: {e}"))
    }

    /// Nearest key frame at or before i.
    fn key_before(&self, i: usize) -> usize { (0..=i).rev().find(|&k| self.index[k].kind == KIND_KEY).unwrap_or(0) }

    fn checkpoint_store(&self, i: usize, buf: &[u32]) {
        if i % CKPT_STRIDE != 0 { return; }
        let mut ck = self.checkpoints.lock().unwrap();
        if ck.contains_key(&i) { return; }
        let mut raw = Vec::with_capacity(buf.len() * 4);
        for w in buf { raw.extend_from_slice(&w.to_le_bytes()); }
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        if enc.write_all(&raw).is_ok() {
            if let Ok(z) = enc.finish() { ck.insert(i, z); }
        }
    }

    /// Checkpoint at the stride boundary at or before idx, if stored and strictly after frame "after".
    fn checkpoint_before(&self, idx: usize, after: Option<usize>) -> Option<(usize, Vec<u32>)> {
        let c = idx - idx % CKPT_STRIDE;
        if let Some(af) = after { if c <= af { return None; } }
        let ck = self.checkpoints.lock().unwrap();
        let z = ck.get(&c)?;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&z[..]).read_to_end(&mut raw).ok()?;
        if raw.len() != self.w as usize * self.h as usize * 4 { return None; }
        Some((c, raw.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()))
    }

    /// Decode frame idx as RGBA words (sequential access applies a single delta).
    pub fn frame_words(&self, idx: usize) -> Result<Vec<u32>, String> {
        if idx >= self.len() { return Err(format!("frame {idx} out of range ({} frames)", self.len())); }
        let mut st = self.state.lock().unwrap();
        let px = self.w as usize * self.h as usize;
        if st.1.len() != px { st.1 = vec![0; px]; st.0 = None; }
        let key = self.key_before(idx);
        let prev = st.0;
        let mut start = match prev { Some(c) if c == idx => return Ok(st.1.clone()), Some(c) if c < idx && c >= key => c + 1, _ => key };
        // Backward seek (or a restart from the key frame): use a stored checkpoint nearer to idx.
        let backward = matches!(prev, Some(c) if c > idx);
        if backward || start == key {
            let floor = if backward { None } else if key > 0 { Some(key - 1) } else { None };
            if let Some((c, words)) = self.checkpoint_before(idx, floor) {
                st.1 = words;
                if c == idx { st.0 = Some(idx); return Ok(st.1.clone()); }
                start = c + 1;
            }
        }
        let mut scratch = Vec::new();
        for i in start..=idx {
            {
                let (cur, buf) = &mut *st;
                if let Err(e) = self.apply(i, buf, &mut scratch) { *cur = None; return Err(e); }
            }
            self.checkpoint_store(i, &st.1);
        }
        st.0 = Some(idx);
        Ok(st.1.clone())
    }

    pub fn frame_rgba(&self, idx: usize) -> Result<Vec<u8>, String> { self.frame_words(idx).map(|w| words_to_rgba(&w)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frames(w: u32, h: u32, n: usize, alpha: bool) -> Vec<Vec<u8>> {
        (0..n).map(|f| {
            let mut v = vec![0u8; (w * h * 4) as usize];
            for p in v.chunks_exact_mut(4) { p[3] = 255; }
            // a moving sparkle + a slowly revealed "text" band
            for k in 0..5 {
                let x = ((f * 3 + k * 7) as u32 % w) as usize;
                let y = ((f + k * 5) as u32 % h) as usize;
                let o = (y * w as usize + x) * 4;
                v[o] = 255; v[o + 1] = (f * 20) as u8; v[o + 2] = 128;
            }
            for x in 0..(f * 2).min(w as usize) { let o = ((h as usize / 2) * w as usize + x) * 4; v[o + 1] = 200; if alpha { v[o + 3] = 200; } }
            v
        }).collect()
    }
    #[test]
    fn varint_and_frame_codec_round_trip() {
        let mut b = Vec::new();
        for v in [0usize, 1, 127, 128, 300, 1 << 20, (1 << 32) - 1] { put_varint(&mut b, v); }
        let mut p = 0;
        for v in [0usize, 1, 127, 128, 300, 1 << 20, (1 << 32) - 1] { assert_eq!(get_varint(&b, &mut p).unwrap(), v); }
        for opaque in [false, true] {
            let prev: Vec<u32> = (0..1000u32).map(|i| 0xff00_0000 | (i * 3)).collect();
            let mut cur = prev.clone();
            cur[0] ^= 9; cur[500] = 0xff000007; cur[501] = 0xff000008; cur[503] = 0xff000001; cur[999] = 0xffadbeef;
            let blob = encode_frame(&cur, Some(&prev), opaque);
            assert!(blob.len() < 48, "sparse delta should be tiny, got {}", blob.len());
            let mut buf = prev.clone();
            apply_frame(&blob, &mut buf, opaque).unwrap();
            assert_eq!(buf, cur);
            let key = encode_frame(&cur, None, opaque);
            let mut z = vec![key_reference(opaque); 1000];
            apply_frame(&key, &mut z, opaque).unwrap();
            assert_eq!(z, cur);
            assert!(apply_frame(&key, &mut vec![0u32; 10], opaque).is_err());
        }
    }
    /// Manual timing on the shipped theme: AMMONITE_BENCH_THEME=DIR cargo test --release -- --ignored --nocapture pingpong_timing
    #[test]
    #[ignore]
    fn pingpong_timing() {
        let Ok(dir) = std::env::var("AMMONITE_BENCH_THEME") else { return };
        let th = crate::theme::Theme::load(std::path::Path::new(&dir)).unwrap();
        let pk = th.packed.as_ref().unwrap();
        let seq: Vec<usize> = (0..pk.len()).chain((th.loop_begin()..pk.len() - 1).rev()).collect();
        let t = std::time::Instant::now();
        for i in &seq { pk.frame_words(*i).unwrap(); }
        let all = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        for i in seq.iter().skip(pk.len()) { pk.frame_words(*i).unwrap(); }
        let back = t.elapsed().as_secs_f64() * 1000.0;
        let n = seq.len() - pk.len();
        let ck = pk.checkpoints.lock().unwrap();
        let bytes: usize = ck.values().map(|v| v.len()).sum();
        println!("pingpong_timing: {} frames, forward+backward {:.2} ms/frame; backward pass {:.2} ms/frame over {n} frames; checkpoints {} ({:.1} MiB)",
            pk.len(), all / seq.len() as f64, back / n as f64, ck.len(), bytes as f64 / 1048576.0);
    }
    #[test]
    fn backward_seek_via_checkpoints_matches_forward_decode() {
        let fs = frames(48, 20, 40, false);
        let mut e = Encoder::new(48, 20, 7, true);
        for f in &fs { e.push(f).unwrap(); }
        let pk = Packed::parse(e.finish()).unwrap();
        let fwd: Vec<Vec<u8>> = (0..40).map(|i| pk.frame_rgba(i).unwrap()).collect();
        for i in (0..40).rev() { assert_eq!(pk.frame_rgba(i).unwrap(), fwd[i], "backward frame {i}"); }
        for i in [39, 3, 20, 19, 0, 36, 7, 7, 12] { assert_eq!(pk.frame_rgba(i).unwrap(), fwd[i], "random frame {i}"); }
    }
    #[test]
    fn packed_round_trip_sequential_and_random() {
        let (w, h) = (64, 36);
        for (alpha, opaque) in [(true, false), (false, true)] {
            let fr = frames(w, h, 25, alpha);
            for deflate in [false, true] {
                let mut e = Encoder::with_options(w, h, 10, deflate, 0, opaque);
                for f in &fr { e.push(f).unwrap(); }
                let bytes = e.finish();
                let raw: usize = fr.iter().map(|f| f.len()).sum();
                assert!(bytes.len() * 4 < raw, "packed {} vs raw {raw}", bytes.len());
                let p = Packed::parse(bytes).unwrap();
                assert_eq!((p.w, p.h, p.len(), p.keyint, p.opaque()), (w, h, 25, 10, opaque));
                for (i, f) in fr.iter().enumerate() { assert_eq!(&p.frame_rgba(i).unwrap(), f, "seq frame {i}"); }
                for &i in &[24usize, 3, 3, 11, 10, 0, 19, 2] { assert_eq!(&p.frame_rgba(i).unwrap(), &fr[i], "random frame {i}"); }
                assert!(p.frame_rgba(25).is_err());
            }
        }
        assert!(Encoder::new(w, h, 10, false).push(&[0u8; 8]).is_err());
        let alpha = frames(w, h, 2, true);
        assert!(Encoder::with_options(w, h, 10, false, 0, true).push(&alpha[1]).is_err(), "opaque mode rejects alpha");
    }
    #[test]
    fn forced_keyframe_at_loop_from() {
        let fr = frames(8, 6, 25, false);
        let mut e = Encoder::new(8, 6, 10, true);
        e.force_key = Some(13);
        for f in &fr { e.push(f).unwrap(); }
        let p = Packed::parse(e.finish()).unwrap();
        let keys: Vec<usize> = (0..25).filter(|&i| p.index[i].kind == KIND_KEY).collect();
        assert_eq!(keys, vec![0, 10, 13, 20], "regular keys plus one at the loop start");
        assert_eq!(p.key_before(13), 13);
        for i in [24, 13, 14, 2, 13] { assert_eq!(p.frame_rgba(i).unwrap(), fr[i], "frame {i} after random access"); }
    }

    #[test]
    fn packed_rejects_corrupt() {
        assert!(Packed::parse(b"nope".to_vec()).is_err());
        let mut e = Encoder::new(8, 8, 4, false);
        e.push(&[1u8; 256]).unwrap();
        e.push(&[2u8; 256]).unwrap();
        let good = e.finish();
        assert!(Packed::parse(good[..good.len() - 1].to_vec()).is_err());
        let mut bad = good.clone();
        bad[HDR + 8] = 9; // codec
        assert!(Packed::parse(bad).is_err());
        let p = Packed::parse(good).unwrap();
        assert_eq!(p.frame_rgba(1).unwrap(), vec![2u8; 256]);
    }
    #[test]
    fn lossy_denoise_bounds_error_and_shrinks() {
        let (w, h) = (64, 36);
        let clean = frames(w, h, 20, false);
        // video-style noise: 0..3 jitter on every colour channel
        let noisy: Vec<Vec<u8>> = clean.iter().enumerate().map(|(f, v)| v.iter().enumerate()
            .map(|(i, &b)| if i % 4 == 3 { b } else { b.saturating_add(((i * 7 + f * 13) % 4) as u8) }).collect()).collect();
        let size = |t: u8| { let mut e = Encoder::with_options(w, h, 30, true, t, true); for f in &noisy { e.push(f).unwrap(); } e.finish() };
        let (lossless, lossy) = (size(0), size(4));
        assert!(lossy.len() * 4 < lossless.len() * 3, "lossy {} vs lossless {}", lossy.len(), lossless.len());
        let p = Packed::parse(lossy).unwrap();
        for (i, f) in noisy.iter().enumerate() {
            let d = rgba_to_words(&p.frame_rgba(i).unwrap());
            let s = rgba_to_words(f);
            assert!(d.iter().zip(&s).all(|(a, b)| max_channel_diff(*a, *b) <= 4), "frame {i} error > threshold");
        }
        assert_eq!(max_channel_diff(0x01020304, 0x01020309), 5);
    }
}
