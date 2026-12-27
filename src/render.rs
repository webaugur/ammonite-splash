//! Theme renderer: decode -> scale -> compose on a small pool of prefetch threads,
//! with a bounded frame cache, so 4K screens still get every frame.
use crate::output::Canvas;
use crate::scale::{compose_xrgb, fit_rect, premultiply, scale_bilinear, xrgb, Rect};
use crate::theme::Theme;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Frame = Arc<Vec<u32>>;

/// nice value for the frame prefetch threads (normal is 0; higher = lower priority).
/// Normal priority: at nice 10 the intro stalled while the rest of the boot and the chime
/// started. Chime writer threads still run above these at -5.
pub const PREFETCH_NICE: libc::c_int = 0;

struct Cache { frames: HashMap<usize, Frame>, used: usize, budget: usize }

struct PState { next: u64, shown: u64, ready: HashMap<u64, Frame>, errors: Vec<String>, stop: bool, delivered: Option<u64> }

struct Shared {
    theme: Theme,
    rect: Rect,
    window: u64,
    cache: Mutex<Cache>,
    st: Mutex<PState>,
    cv: Condvar,
}

impl Shared {
    fn build(&self, idx: usize) -> Result<Frame, String> {
        if let Some(f) = self.cache.lock().unwrap().frames.get(&idx) { return Ok(f.clone()); }
        let img = self.theme.load_frame(idx)?;
        let r = self.rect;
        let (w, h) = (r.w, r.h);
        let px: Frame = Arc::new(compose_xrgb(&scale_bilinear(&premultiply(&img.rgba), img.w, img.h, w, h), self.theme.background));
        let mut c = self.cache.lock().unwrap();
        let bytes = px.len() * 4;
        // The repeating tail is what gets shown for minutes: when the cache is full, make room for it by
        // dropping frames of the one-time intro, so the loop costs no decoding after its first pass.
        if c.used + bytes > c.budget && self.theme.looping() && idx >= self.theme.loop_begin() {
            let lb = self.theme.loop_begin();
            let victims: Vec<usize> = c.frames.keys().copied().filter(|&k| k < lb).collect();
            for k in victims { if c.used + bytes <= c.budget { break; } if c.frames.remove(&k).is_some() { c.used -= bytes; } }
        }
        if c.used + bytes <= c.budget { c.frames.insert(idx, px.clone()); c.used += bytes; }
        Ok(px)
    }
    fn index(&self, n: u64) -> usize {
        self.theme.frame_for(n)
    }
    /// Frames past the end of a play-once theme are all the last frame: nothing more to prefetch.
    fn finite_end(&self) -> Option<u64> {
        if self.theme.looping() { None } else { Some(self.theme.len() as u64) }
    }
}

fn worker(s: Arc<Shared>) {
    loop {
        let n = {
            let mut st = s.st.lock().unwrap();
            loop {
                if st.stop { return; }
                let past_end = s.finite_end().map_or(false, |e| st.next >= e);
                if !past_end && st.next <= st.shown + s.window { break; }
                st = s.cv.wait(st).unwrap();
            }
            let n = st.next;
            st.next += 1;
            n
        };
        let res = s.build(s.index(n));
        let mut st = s.st.lock().unwrap();
        match res {
            Ok(f) => {
                // Keep a slightly late frame: showing it is better than holding the screen still.
                if n >= st.shown || st.delivered.map_or(true, |d| n > d) { st.ready.insert(n, f); }
            }
            Err(e) => st.errors.push(e),
        }
        s.cv.notify_all();
    }
}

pub struct Renderer {
    s: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    /// The last frame handed out, shown again rather than stalling on (or re-reading) a late one.
    last: Option<Frame>,
}

/// Composed XRGB pixels for one theme frame at the renderer's rect size.
pub type Pixels = Frame;

impl Renderer {
    pub fn new(theme: Theme, sw: u32, sh: u32, cache_budget_bytes: usize) -> Result<Renderer, String> {
        let first = theme.load_frame(0)?;
        let m = &theme.manifest;
        let rect = fit_rect(first.w, first.h, sw, sh, m.fit, m.max_fraction, m.max_scale);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1)).clamp(1, 4);
        let s = Arc::new(Shared {
            theme, rect, window: (threads as u64 * 2).max(4),
            cache: Mutex::new(Cache { frames: HashMap::new(), used: 0, budget: cache_budget_bytes }),
            st: Mutex::new(PState { next: 0, shown: 0, ready: HashMap::new(), errors: Vec::new(), stop: false, delivered: None }),
            cv: Condvar::new(),
        });
        // Decode/scale threads run at normal priority, below the chime writer threads.
        let workers = (0..threads).map(|_| { let s = s.clone(); std::thread::spawn(move || {
            // SAFETY: setpriority on the calling thread (who = 0 = self on Linux); failure is ignored.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, PREFETCH_NICE); }
            worker(s)
        }) }).collect();
        Ok(Renderer { s, workers, last: None })
    }

    pub fn rect(&self) -> Rect { self.s.rect }
    pub fn threads(&self) -> usize { self.workers.len() }

    /// Composed pixels for absolute frame counter n. Waits up to `wait` for a prefetch thread;
    /// if the frame is still not ready, returns Ok(None) (caller keeps the previous frame on
    /// screen) instead of decoding it again on this thread, which used to fight the prefetch
    /// threads for the disk. Only the very first frame is ever built synchronously.
    pub fn frame(&mut self, n: u64, wait: Duration) -> Result<Option<Frame>, String> {
        let s = self.s.clone();
        let n = s.finite_end().map_or(n, |e| n.min(e - 1));
        {
            let mut st = s.st.lock().unwrap();
            st.shown = n;
            let delivered = st.delivered;
            st.ready.retain(|&k, _| k >= n || (delivered.map_or(false, |d| k > d) && n - k <= 24));
            if st.next < n { st.next = n; }
            s.cv.notify_all();
            let deadline = Instant::now() + wait;
            loop {
                if let Some(e) = st.errors.pop() { return Err(e); }
                if let Some(f) = st.ready.get(&n) {
                    let f = f.clone();
                    st.delivered = Some(n);
                    st.ready.retain(|&k, _| k >= n);
                    drop(st);
                    self.last = Some(f.clone());
                    return Ok(Some(f));
                }
                let now = Instant::now();
                if now >= deadline { break; }
                st = s.cv.wait_timeout(st, deadline - now).unwrap().0;
            }
            if self.last.is_some() {
                let late = st.ready.keys().copied().filter(|&k| k < n && st.delivered.map_or(false, |d| k > d)).max();
                if let Some(k) = late {
                    let f = st.ready[&k].clone();
                    st.delivered = Some(k);
                    st.ready.retain(|&j, _| j > k);
                    drop(st);
                    self.last = Some(f.clone());
                    return Ok(Some(f));
                }
                return Ok(None);
            }
        }
        let f = s.build(s.index(n))?;
        s.st.lock().unwrap().delivered = Some(n);
        self.last = Some(f.clone());
        Ok(Some(f))
    }

    /// Give the intro a small decoded buffer before the animation clock starts.
    pub fn prebuffer(&mut self, limit: Duration) {
        let deadline = Instant::now() + limit;
        let want = (self.s.theme.len() as u64).min(4);
        let mut st = self.s.st.lock().unwrap();
        while (st.ready.len() as u64) < want && st.errors.is_empty() {
            let now = Instant::now();
            if now >= deadline { break; }
            st = self.s.cv.wait_timeout(st, deadline - now).unwrap().0;
        }
    }

    /// The most recently shown frame (for redraws, e.g. a progress update, while the next is late).
    pub fn last(&self) -> Option<Frame> { self.last.clone() }

    pub fn draw(&self, px: &Frame, c: &mut Canvas, fresh: bool, progress: Option<u8>) {
        let s = &self.s;
        let bg = xrgb(s.theme.background);
        let r = s.rect;
        if fresh { c.fill(bg); }
        c.blit(&px, r.w, r.h, r.x, r.y);
        if s.theme.manifest.progress_bar {
            if let Some(p) = progress {
                let bw = (c.w / 4).max(16) as i32;
                let bh = (c.h / 270).max(3) as i32;
                let x = (c.w as i32 - bw) / 2;
                let y = (r.y + r.h as i32 + c.h as i32 / 40).min(c.h as i32 - bh - c.h as i32 / 20);
                let fg = s.theme.progress_color;
                let b = s.theme.background;
                let track = [0, 1, 2].map(|i| ((b[i] as u32 * 4 + fg[i] as u32) / 5) as u8);
                c.fill_rect(x, y, bw, bh, xrgb(track));
                c.fill_rect(x, y, bw * p as i32 / 100, bh, xrgb(fg));
            }
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.s.st.lock().unwrap().stop = true;
        self.s.cv.notify_all();
        for w in self.workers.drain(..) { let _ = w.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_completed_frame_is_shown_instead_of_freezing() {
        let dir = std::env::temp_dir().join(format!("ammonite-render-late-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..4 {
            crate::output::write_png(&dir.join(format!("{i}.png")), 4, 4, &[i * 40; 16]).unwrap();
        }
        std::fs::write(dir.join("theme.json"), r##"{"name":"t","fps":24,"loop":false,"frames":["0.png","1.png","2.png","3.png"]}"##).unwrap();
        let theme = Theme::load(&dir).unwrap();
        let mut r = Renderer::new(theme, 4, 4, 1 << 20).unwrap();
        r.prebuffer(Duration::from_secs(2));
        // Stop the workers so the test controls exactly which frames are ready.
        {
            let mut st = r.s.st.lock().unwrap();
            st.stop = true;
            r.s.cv.notify_all();
        }
        for w in r.workers.drain(..) { w.join().unwrap(); }
        let first: Frame = Arc::new(vec![0; 16]);
        let second: Frame = Arc::new(vec![1; 16]);
        {
            let mut st = r.s.st.lock().unwrap();
            st.ready.clear();
            st.ready.insert(0, first.clone());
            st.ready.insert(1, second.clone());
        }
        assert!(Arc::ptr_eq(&r.frame(0, Duration::ZERO).unwrap().unwrap(), &first));
        // Frame 3 is not ready, but frame 1 finished late: advance to it.
        assert!(Arc::ptr_eq(&r.frame(3, Duration::ZERO).unwrap().unwrap(), &second));
        // Nothing newer: keep the previous frame.
        assert!(r.frame(3, Duration::ZERO).unwrap().is_none());
        drop(r);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prefetch_is_not_lowered_below_normal_priority() {
        assert_eq!(PREFETCH_NICE, 0);
    }
}
