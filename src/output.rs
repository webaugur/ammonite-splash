//! Output backends share this tiny interface.
use std::path::PathBuf;

pub struct Canvas<'a> {
    pub w: u32,
    pub h: u32,
    /// Row stride in pixels.
    pub stride: usize,
    pub pixels: &'a mut [u32],
}

impl Canvas<'_> {
    pub fn fill(&mut self, c: u32) { self.fill_rect(0, 0, self.w as i32, self.h as i32, c); }
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let (x0, y0) = (x.max(0) as usize, y.max(0) as usize);
        let x1 = (x + w).clamp(0, self.w as i32) as usize;
        let y1 = (y + h).clamp(0, self.h as i32) as usize;
        if x0 >= x1 { return; }
        for yy in y0..y1 { self.pixels[yy * self.stride + x0..yy * self.stride + x1].fill(c); }
    }
    /// Copy an sw x sh XRGB block at (x, y), clipped to the canvas.
    pub fn blit(&mut self, src: &[u32], sw: u32, sh: u32, x: i32, y: i32) {
        let sx0 = (-x).max(0) as usize;
        let sy0 = (-y).max(0) as usize;
        let dx0 = x.max(0) as usize;
        let dy0 = y.max(0) as usize;
        let cw = (sw as i64 - sx0 as i64).min(self.w as i64 - dx0 as i64);
        let ch = (sh as i64 - sy0 as i64).min(self.h as i64 - dy0 as i64);
        if cw <= 0 || ch <= 0 { return; }
        for r in 0..ch as usize {
            let s = (sy0 + r) * sw as usize + sx0;
            let d = (dy0 + r) * self.stride + dx0;
            self.pixels[d..d + cw as usize].copy_from_slice(&src[s..s + cw as usize]);
        }
    }
}

pub trait Output {
    fn name(&self) -> &'static str;
    fn size(&self) -> (u32, u32);
    /// Draw into the back buffer (bool = buffer contents are undefined/fresh) and present it.
    fn render(&mut self, draw: &mut dyn FnMut(&mut Canvas, bool)) -> Result<(), String>;
    /// Stop touching the display: keep the last frame scanned out and drop DRM master.
    fn deactivate(&mut self) -> Result<(), String>;
    /// DRM can keep animating until the compositor process starts.
    fn can_defer_handoff(&self) -> bool { false }
    /// Update the buffer already on screen without DRM master or any mode setting.
    fn supports_released_animation(&self) -> bool { false }
    fn render_released(&mut self, _draw: &mut dyn FnMut(&mut Canvas, bool)) -> Result<(), String> { Ok(()) }
    /// Whether we can tell that a compositor replaced our scanout.
    fn can_detect_handoff(&self) -> bool { false }
    fn handed_off(&mut self) -> bool { false }
    /// Called on clean exit when no compositor took over (restore console if possible).
    fn restore(&mut self) {}
    /// The display device vanished (e.g. simpledrm unplugged when amdgpu/i915 loads).
    fn lost(&self) -> bool { false }
    /// After lost(): one non-blocking attempt to switch to a newly available display device.
    /// Ok(true) = switched (size() may have changed; the next render is a fresh full frame).
    fn reopen(&mut self) -> Result<bool, String> { Ok(false) }
    /// Cheap periodic health check (also while holding the last frame): marks the output lost if
    /// its device vanished, or if a better (vsynced) device appeared while on a firmware framebuffer.
    fn poll(&mut self) {}
    /// Whether presents are vsynced page flips (false for simpledrm/fbdev style outputs).
    fn vsync(&self) -> bool { false }
    /// Human-readable device/driver description for logs.
    fn describe(&self) -> String { self.name().to_string() }
}

/// Off-screen output: renders to memory and optionally writes preview PNGs.
pub struct HeadlessOutput {
    w: u32,
    h: u32,
    buf: Vec<u32>,
    preview: Option<PathBuf>,
    max_previews: usize,
    written: usize,
    started: bool,
}

impl HeadlessOutput {
    pub fn new(w: u32, h: u32, preview: Option<PathBuf>, max_previews: usize) -> Result<Self, String> {
        if let Some(d) = &preview { std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?; }
        Ok(HeadlessOutput { w, h, buf: vec![0; w as usize * h as usize], preview, max_previews, written: 0, started: false })
    }
    pub fn save_png(&self, name: &str) -> Result<(), String> {
        let Some(dir) = &self.preview else { return Ok(()) };
        write_png(&dir.join(name), self.w, self.h, &self.buf)
    }
}

pub fn write_png(path: &std::path::Path, w: u32, h: u32, xrgb: &[u32]) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let rgb: Vec<u8> = xrgb.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb)).map_err(|e| e.to_string())
}

impl Output for HeadlessOutput {
    fn name(&self) -> &'static str { "headless" }
    fn size(&self) -> (u32, u32) { (self.w, self.h) }
    fn render(&mut self, draw: &mut dyn FnMut(&mut Canvas, bool)) -> Result<(), String> {
        let fresh = !self.started;
        self.started = true;
        draw(&mut Canvas { w: self.w, h: self.h, stride: self.w as usize, pixels: &mut self.buf }, fresh);
        if self.written < self.max_previews {
            self.save_png(&format!("frame-{:04}.png", self.written))?;
            self.written += 1;
        }
        Ok(())
    }
    fn deactivate(&mut self) -> Result<(), String> { self.save_png("handoff-last-frame.png") }
}
