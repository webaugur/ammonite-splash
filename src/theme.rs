//! Theme manifest (theme.json) + frame loading.
use serde::Deserialize;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use crate::pack::Packed;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    /// Scale (up or down) to fit inside max_fraction of the screen, keeping aspect.
    #[default]
    Contain,
    /// Native size; only downscaled if it would not fit the screen.
    Center,
    /// Largest whole-number scale that fits (pixel-crisp), fractional downscale if < 1.
    Integer,
    /// Fill the whole screen keeping aspect (edges cropped).
    Cover,
}

fn default_fps() -> f32 { 30.0 }
fn default_true() -> bool { true }
fn default_bg() -> String { "#000000".into() }
fn default_fg() -> String { "#ffffff".into() }
fn default_frac() -> f32 { 1.0 }

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_fps")]
    pub fps: f32,
    #[serde(default = "default_true", rename = "loop")]
    pub looping: bool,
    /// Frame index the loop restarts from (lets a theme have an intro).
    #[serde(default)]
    pub loop_start: usize,
    /// Play frames 0..end once, then loop from this frame to the last one until the splash is told to
    /// stop. Implies looping even when "loop" is false; takes precedence over loop_start. The packer puts a
    /// keyframe here, so restarting the loop is one cheap keyframe decode, not a run of deltas.
    #[serde(default)]
    pub loop_from: Option<usize>,
    /// Run the loop forwards then backwards (frame k, k+1 ... last, last-1 ... k) instead of jumping back.
    #[serde(default)]
    pub loop_pingpong: bool,
    #[serde(default = "default_bg")]
    pub background: String,
    #[serde(default)]
    pub fit: Fit,
    /// Fraction (0..1] of the screen the animation box may occupy.
    #[serde(default = "default_frac")]
    pub max_fraction: f32,
    /// Optional cap on the upscale factor.
    #[serde(default)]
    pub max_scale: Option<f32>,
    /// Required for raw .rgba / .bgra frames.
    #[serde(default)]
    pub raw_width: Option<u32>,
    #[serde(default)]
    pub raw_height: Option<u32>,
    #[serde(default)]
    pub progress_bar: bool,
    #[serde(default = "default_fg")]
    pub progress_color: String,
    /// Startup chime WAV, relative to the theme dir (48 kHz 16-bit PCM recommended).
    #[serde(default)]
    pub chime: Option<String>,
    /// Seamless loop played after the chime while the desktop is still starting (same format as the
    /// chime: 48 kHz 16-bit stereo recommended), relative to the theme dir. Optional.
    #[serde(default)]
    pub wait_chime: Option<String>,
    /// Packed animation (.amsa) relative to the theme dir; preferred over `frames` when present.
    #[serde(default)]
    pub packed: Option<String>,
    /// Loose frame files (PNG / raw). Optional when `packed` is set; used as the fallback.
    #[serde(default)]
    pub frames: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Theme {
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub background: [u8; 3],
    pub progress_color: [u8; 3],
    pub frames: Vec<PathBuf>,
    /// The packed animation, loaded into RAM with one sequential read.
    pub packed: Option<Arc<Packed>>,
}

/// Straight-alpha RGBA8 image.
#[derive(Debug, Clone)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub fn parse_color(s: &str) -> Result<[u8; 3], String> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("bad colour {s:?} (want #rrggbb)"));
    }
    let v = u32::from_str_radix(h, 16).map_err(|e| e.to_string())?;
    Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// Resolve a theme name or directory path.
pub fn resolve(name_or_dir: &str, themes_dir: &Path) -> PathBuf {
    if name_or_dir.contains('/') { PathBuf::from(name_or_dir) } else { themes_dir.join(name_or_dir) }
}

impl Theme {
    pub fn load(dir: &Path) -> Result<Theme, String> {
        let p = dir.join("theme.json");
        let mut s = String::new();
        File::open(&p).and_then(|mut f| f.read_to_string(&mut s)).map_err(|e| format!("{}: {e}", p.display()))?;
        let mut t = Theme::from_json(&s, dir)?;
        if let Some(p) = t.manifest.packed.as_ref().map(|p| dir.join(p)) {
            if p.is_file() {
                let pk = Packed::read(&p)?;
                if t.loop_begin() >= pk.len() { return Err("loop_start/loop_from beyond last frame".into()); }
                t.packed = Some(Arc::new(pk));
                return Ok(t);
            }
            if t.frames.is_empty() { return Err(format!("missing packed animation {}", p.display())); }
            crate::log!("{} missing; falling back to {} loose frames", p.display(), t.frames.len());
        }
        for f in &t.frames {
            if !f.is_file() { return Err(format!("missing frame {}", f.display())); }
        }
        Ok(t)
    }

    /// Parse + validate a manifest without touching the filesystem.
    pub fn from_json(json: &str, dir: &Path) -> Result<Theme, String> {
        let m: Manifest = serde_json::from_str(json).map_err(|e| format!("theme.json: {e}"))?;
        if !(m.fps > 0.0 && m.fps <= 240.0) { return Err(format!("fps {} out of range (0,240]", m.fps)); }
        if m.frames.is_empty() && m.packed.is_none() { return Err("theme has no frames".into()); }
        if !m.frames.is_empty() && m.loop_from.unwrap_or(m.loop_start) >= m.frames.len() { return Err("loop_start/loop_from beyond last frame".into()); }
        if !(m.max_fraction > 0.0 && m.max_fraction <= 1.0) { return Err("max_fraction must be in (0,1]".into()); }
        if let Some(s) = m.max_scale { if s <= 0.0 { return Err("max_scale must be > 0".into()); } }
        let raw = m.frames.iter().any(|f| f.ends_with(".rgba") || f.ends_with(".bgra"));
        if raw && (m.raw_width.unwrap_or(0) == 0 || m.raw_height.unwrap_or(0) == 0) {
            return Err("raw frames need raw_width and raw_height".into());
        }
        let background = parse_color(&m.background)?;
        let progress_color = parse_color(&m.progress_color)?;
        let frames = m.frames.iter().map(|f| dir.join(f)).collect();
        Ok(Theme { dir: dir.to_path_buf(), manifest: m, background, progress_color, frames, packed: None })
    }

    /// Does the animation repeat (loop, or a loop_from tail) rather than hold its last frame?
    pub fn looping(&self) -> bool { self.manifest.looping || self.manifest.loop_from.is_some() }
    /// First frame of the repeating part.
    pub fn loop_begin(&self) -> usize { self.manifest.loop_from.unwrap_or(self.manifest.loop_start) }
    /// Frame to show for the absolute frame counter n.
    pub fn frame_for(&self, n: u64) -> usize {
        frame_index_pp(n, self.len(), self.looping(), self.loop_begin(), self.manifest.loop_pingpong)
    }

    pub fn len(&self) -> usize { self.packed.as_ref().map_or(self.frames.len(), |p| p.len()) }

    /// The theme's wait loop, if it declares one and the file exists.
    pub fn wait_chime_path(&self) -> Option<PathBuf> {
        self.manifest.wait_chime.as_ref().map(|c| self.dir.join(c)).filter(|p| p.is_file())
    }
    /// The theme's own chime, if it declares one and the file exists.
    pub fn chime_path(&self) -> Option<PathBuf> {
        self.manifest.chime.as_ref().map(|c| self.dir.join(c)).filter(|p| p.is_file())
    }
    pub fn is_empty(&self) -> bool { self.len() == 0 }

    pub fn load_frame(&self, idx: usize) -> Result<Image, String> {
        if let Some(pk) = &self.packed { return Ok(Image { w: pk.w, h: pk.h, rgba: pk.frame_rgba(idx)? }); }
        let p = self.frames.get(idx).ok_or_else(|| format!("frame {idx} out of range"))?;
        let name = p.to_string_lossy();
        if name.ends_with(".rgba") || name.ends_with(".bgra") {
            let (w, h) = (self.manifest.raw_width.unwrap_or(0), self.manifest.raw_height.unwrap_or(0));
            let mut v = std::fs::read(p).map_err(|e| format!("{name}: {e}"))?;
            let need = w as usize * h as usize * 4;
            if v.len() < need { return Err(format!("{name}: {} bytes, need {need}", v.len())); }
            v.truncate(need);
            if name.ends_with(".bgra") { for px in v.chunks_exact_mut(4) { px.swap(0, 2); } }
            return Ok(Image { w, h, rgba: v });
        }
        decode_png(p)
    }
}

pub fn decode_png(p: &Path) -> Result<Image, String> {
    let name = p.display();
    let f = File::open(p).map_err(|e| format!("{name}: {e}"))?;
    let mut dec = png::Decoder::new(BufReader::new(f));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut rd = dec.read_info().map_err(|e| format!("{name}: {e}"))?;
    let mut buf = vec![0u8; rd.output_buffer_size()];
    let info = rd.next_frame(&mut buf).map_err(|e| format!("{name}: {e}"))?;
    let (w, h) = (info.width, info.height);
    let px = w as usize * h as usize;
    let src = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => src[..px * 4].to_vec(),
        png::ColorType::Rgb => src.chunks_exact(3).take(px).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => src.chunks_exact(2).take(px).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => src.iter().take(px).flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err(format!("{name}: unexpanded palette image")),
    };
    Ok(Image { w, h, rgba })
}

/// Like frame_index, optionally bouncing: after the last frame the loop runs backwards to loop_start and
/// forwards again, so the seam has no jump at all.
pub fn frame_index_pp(n: u64, len: usize, looping: bool, loop_start: usize, pingpong: bool) -> usize {
    let l = len.saturating_sub(loop_start) as u64;
    if !pingpong || !looping || n < len as u64 || l < 3 { return frame_index(n, len, looping, loop_start); }
    let period = 2 * (l - 1);
    let q = (n - loop_start as u64) % period;
    loop_start + if q < l { q } else { period - q } as usize
}

/// Map an absolute frame counter onto a frame index (looping or holding the last frame).
pub fn frame_index(n: u64, len: usize, looping: bool, loop_start: usize) -> usize {
    let len64 = len as u64;
    if n < len64 { return n as usize; }
    if !looping { return len - 1; }
    let span = (len - loop_start) as u64;
    loop_start + ((n - len64) % span) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_defaults_and_paths() {
        let t = Theme::from_json(r##"{"frames":["frames/0001.png","frames/0002.png"]}"##, Path::new("/t")).unwrap();
        assert_eq!(t.manifest.fps, 30.0);
        assert!(t.manifest.looping);
        assert_eq!(t.manifest.fit, Fit::Contain);
        assert_eq!(t.background, [0, 0, 0]);
        assert_eq!(t.frames[1], PathBuf::from("/t/frames/0002.png"));
    }
    #[test]
    fn manifest_wait_chime_is_optional() {
        let t = Theme::from_json(r##"{"frames":["a.png"]}"##, Path::new("/t")).unwrap();
        assert_eq!(t.manifest.wait_chime, None);
        assert_eq!(t.wait_chime_path(), None);
        let t = Theme::from_json(r##"{"frames":["a.png"],"chime":"chime.wav","wait_chime":"wait.wav"}"##, Path::new("/nonexistent")).unwrap();
        assert_eq!(t.manifest.wait_chime.as_deref(), Some("wait.wav"));
        assert_eq!(t.wait_chime_path(), None, "missing file is ignored, like a missing chime");
        let dir = std::env::temp_dir().join(format!("ammonite-wait-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("wait.wav"), b"x").unwrap();
        let t = Theme::from_json(r##"{"frames":["a.png"],"wait_chime":"wait.wav"}"##, &dir).unwrap();
        assert_eq!(t.wait_chime_path(), Some(dir.join("wait.wav")));
        std::fs::remove_dir_all(&dir).ok();
    }
    #[test]
    fn manifest_full() {
        let t = Theme::from_json(r##"{"name":"w","fps":24,"loop":false,"loop_start":1,"background":"#102030",
            "fit":"integer","max_fraction":0.5,"max_scale":2,"progress_bar":true,"progress_color":"ff8800",
            "frames":["a.png","b.png","c.png"],"future_field":1}"##, Path::new("/x")).unwrap();
        assert_eq!(t.manifest.fit, Fit::Integer);
        assert_eq!(t.background, [0x10, 0x20, 0x30]);
        assert_eq!(t.progress_color, [0xff, 0x88, 0]);
        assert!(!t.manifest.looping);
        assert_eq!(t.manifest.max_scale, Some(2.0));
    }
    #[test]
    fn manifest_rejects_bad() {
        let d = Path::new("/x");
        assert!(Theme::from_json(r#"{"frames":[]}"#, d).is_err());
        assert!(Theme::from_json(r#"{"fps":0,"frames":["a.png"]}"#, d).is_err());
        assert!(Theme::from_json(r#"{"loop_start":1,"frames":["a.png"]}"#, d).is_err());
        assert!(Theme::from_json(r#"{"background":"red","frames":["a.png"]}"#, d).is_err());
        assert!(Theme::from_json(r#"{"frames":["a.rgba"]}"#, d).is_err());
        assert!(Theme::from_json(r#"{"max_fraction":1.5,"frames":["a.png"]}"#, d).is_err());
        assert!(Theme::from_json("not json", d).is_err());
    }
    #[test]
    fn packed_theme_loads_and_falls_back() {
        let d = std::env::temp_dir().join(format!("ammonite-splash-theme-packed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut e = crate::pack::Encoder::with_options(4, 2, 2, true, 0, true);
        for s in [10u8, 20, 30] { e.push(&[s, s, s, 255].repeat(8)).unwrap(); }
        std::fs::write(d.join("frames.amsa"), e.finish()).unwrap();
        // packed only: no loose frames needed
        std::fs::write(d.join("theme.json"), r#"{"packed":"frames.amsa","loop":false}"#).unwrap();
        let t = Theme::load(&d).unwrap();
        assert!(t.packed.is_some() && t.frames.is_empty());
        assert_eq!(t.len(), 3);
        let f = t.load_frame(2).unwrap();
        assert_eq!((f.w, f.h, &f.rgba[..4]), (4, 2, &[30u8, 30, 30, 255][..]));
        assert!(t.load_frame(3).is_err());
        // loop_start is checked against the packed frame count
        std::fs::write(d.join("theme.json"), r#"{"packed":"frames.amsa","loop_start":3}"#).unwrap();
        assert!(Theme::load(&d).is_err());
        // packed file missing + no frames = error; missing + frames = PNG fallback
        std::fs::write(d.join("theme.json"), r#"{"packed":"gone.amsa"}"#).unwrap();
        assert!(Theme::load(&d).unwrap_err().contains("missing packed"));
        std::fs::write(d.join("a.rgba"), [1u8; 32]).unwrap();
        std::fs::write(d.join("theme.json"), r#"{"packed":"gone.amsa","raw_width":4,"raw_height":2,"frames":["a.rgba"]}"#).unwrap();
        let t = Theme::load(&d).unwrap();
        assert!(t.packed.is_none() && t.len() == 1);
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn loop_from_and_pingpong_parse_and_validate() {
        let t = Theme::from_json(r##"{"loop":false,"frames":["a","b","c","d"]}"##, Path::new("/t")).unwrap();
        assert!(!t.looping());
        let t = Theme::from_json(r##"{"loop":false,"loop_from":2,"frames":["a","b","c","d"]}"##, Path::new("/t")).unwrap();
        assert!(t.looping(), "loop_from implies looping");
        assert_eq!(t.loop_begin(), 2);
        assert!(!t.manifest.loop_pingpong);
        let t = Theme::from_json(r##"{"loop_from":1,"loop_start":3,"loop_pingpong":true,"frames":["a","b","c","d"]}"##, Path::new("/t")).unwrap();
        assert_eq!(t.loop_begin(), 1, "loop_from wins over loop_start");
        assert!(t.manifest.loop_pingpong);
        assert!(Theme::from_json(r##"{"loop_from":4,"frames":["a","b","c","d"]}"##, Path::new("/t")).is_err());
        let old = Theme::from_json(r##"{"loop":true,"loop_start":1,"frames":["a","b","c"]}"##, Path::new("/t")).unwrap();
        assert_eq!((old.looping(), old.loop_begin()), (true, 1), "old loop/loop_start themes unchanged");
    }

    #[test]
    fn frame_for_progression_forward_and_pingpong() {
        // 6 frames, loop from 3: play 0..5 once, then 3,4,5,3,4,5 ...
        let t = Theme::from_json(r##"{"loop_from":3,"frames":["a","b","c","d","e","f"]}"##, Path::new("/t")).unwrap();
        let seq: Vec<usize> = (0..16).map(|n| t.frame_for(n)).collect();
        assert_eq!(seq, vec![0,1,2,3,4,5, 3,4,5,3,4,5,3,4,5,3]);
        // ping-pong: ... 5 then 4,3,4,5,4,3,4,5 : no repeated frame and no jump at either end
        let t = Theme::from_json(r##"{"loop_from":3,"loop_pingpong":true,"frames":["a","b","c","d","e","f"]}"##, Path::new("/t")).unwrap();
        let seq: Vec<usize> = (0..16).map(|n| t.frame_for(n)).collect();
        assert_eq!(seq, vec![0,1,2,3,4,5, 4,3,4,5,4,3,4,5,4,3]);
        for w in seq.windows(2) { assert!((w[0] as i64 - w[1] as i64).abs() == 1, "{seq:?}"); }
        // a 2-frame loop cannot bounce: falls back to forward
        assert_eq!(frame_index_pp(7, 4, true, 2, true), frame_index(7, 4, true, 2));
        // play-once theme with no loop_from still holds the last frame
        let t = Theme::from_json(r##"{"loop":false,"frames":["a","b","c"]}"##, Path::new("/t")).unwrap();
        assert_eq!((t.frame_for(2), t.frame_for(9)), (2, 2));
    }

    #[test]
    fn frame_index_loops() {
        assert_eq!(frame_index(0, 4, true, 0), 0);
        assert_eq!(frame_index(5, 4, true, 0), 1);
        assert_eq!(frame_index(4, 4, true, 2), 2);
        assert_eq!(frame_index(5, 4, true, 2), 3);
        assert_eq!(frame_index(6, 4, true, 2), 2);
        assert_eq!(frame_index(99, 4, false, 0), 3);
    }
}
