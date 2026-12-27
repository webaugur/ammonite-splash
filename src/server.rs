//! The splash main loop: animate, serve the control socket, hand off.
use crate::chime::{self, ChimeOpts};
use crate::ipc::{parse_command, Controller, Effect, State};
use crate::log;
use crate::output::Output;
use crate::render::Renderer;
use crate::theme::Theme;
use crate::vt::KdGuard;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static TERM: AtomicBool = AtomicBool::new(false);
extern "C" fn on_term(_: libc::c_int) { TERM.store(true, Ordering::SeqCst); }

pub fn install_signal_handlers() {
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

pub struct Config {
    pub socket: PathBuf,
    pub chime: Option<ChimeOpts>,
    /// After deactivate, how long a quit waits for the compositor's first frame.
    pub quit_wait: Duration,
    pub cache_budget: usize,
}

#[derive(Debug, Default)]
pub struct Summary { pub frames: u64, pub deactivated: bool, pub handed_off: bool, pub reopened: u32, pub lost: bool }

fn bind(path: &PathBuf) -> Result<UnixListener, String> {
    if path.exists() {
        if UnixStream::connect(path).is_ok() { return Err(format!("{} is live: another ammonite-splash is running", path.display())); }
        let _ = std::fs::remove_file(path);
    }
    if let Some(d) = path.parent() { let _ = std::fs::create_dir_all(d); }
    let l = UnixListener::bind(path).map_err(|e| format!("bind {}: {e}", path.display()))?;
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(l)
}

fn serve_one(mut s: UnixStream, ctl: &mut Controller) -> Effect {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let mut line = String::new();
    let rd = s.try_clone().map(BufReader::new).and_then(|mut r| r.read_line(&mut line));
    let (reply, eff) = match rd {
        Ok(_) => match parse_command(&line) { Ok(c) => ctl.handle(c), Err(e) => (format!("err {e}"), Effect::None) },
        Err(e) => (format!("err {e}"), Effect::None),
    };
    let _ = s.write_all(format!("{reply}\n").as_bytes());
    eff
}

/// GDM and the Live ISO autologin start GNOME Shell. Other display managers keep the old,
/// immediate handoff.
fn gnome_display_manager() -> bool {
    if let Ok(p) = std::fs::canonicalize("/etc/systemd/system/display-manager.service") {
        if let Some(n) = p.file_name().and_then(|n| n.to_str()) {
            return matches!(n, "gdm.service" | "gdm3.service" | "ammonite-autologin.service");
        }
    }
    std::path::Path::new("/etc/systemd/system/graphical.target.wants/ammonite-autologin.service").exists()
}

fn compositor_running() -> Option<String> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for e in entries.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) { continue; }
        if let Ok(comm) = std::fs::read_to_string(e.path().join("comm")) {
            let comm = comm.trim_end();
            if matches!(comm, "gnome-shell" | "Xorg" | "Xorg.bin" | "X" | "Xorg.wrap" | "weston" |
                        "sway" | "kwin_wayland" | "mutter" | "cage" | "labwc" | "Hyprland") {
                return Some(comm.to_string());
            }
        }
    }
    None
}

fn release_display(out: &mut dyn Output, sum: &mut Summary) {
    sum.deactivated = true;
    match out.deactivate() {
        Ok(()) => log!("deactivated: current frame left on screen ({} output released)", out.name()),
        Err(e) => log!("deactivate: {e}"),
    }
}

/// Keep drawing into the splash's own scanout buffer after DRM master has been released.
#[allow(clippy::too_many_arguments)]
fn animate_released(out: &mut dyn Output, r: &mut Renderer, theme: &Theme, start: Instant,
                    last_idx: &mut Option<usize>, sum: &mut Summary, progress: Option<u8>) {
    if !out.supports_released_animation() { return; }
    let n = (start.elapsed().as_secs_f64() * theme.manifest.fps as f64) as u64;
    let idx = theme.frame_for(n);
    if *last_idx == Some(idx) { return; }
    if let Ok(Some(px)) = r.frame(n, Duration::ZERO) {
        match out.render_released(&mut |c, fresh| r.draw(&px, c, fresh, progress)) {
            Ok(()) => { *last_idx = Some(idx); sum.frames += 1; }
            Err(e) => log!("retained framebuffer: {e}"),
        }
    }
}

pub fn run(theme: Theme, out: &mut dyn Output, cfg: &Config, kd: Option<&KdGuard>) -> Result<Summary, String> {
    let listener = bind(&cfg.socket)?;
    let (mut w, mut h) = out.size();
    let fps = theme.manifest.fps as f64;
    // Wait at most about one frame period for a prefetched frame before keeping the old one.
    let frame_wait = Duration::from_secs_f64((1.0 / fps).clamp(0.010, 0.5));
    let (len, looping) = (theme.len(), theme.looping());
    log!("{} output {w}x{h}, theme {:?} ({} frames @ {fps} fps, loop={looping}), socket {}",
        out.name(), theme.manifest.name, len, cfg.socket.display());
    log!("display {}{}", out.describe(), if out.vsync() { " (vsync page flips)" } else { " (no vsync: present only on frame change)" });
    let mut r = Renderer::new(theme.clone(), w, h, cfg.cache_budget)?;
    log!("render: {:?} on {w}x{h}, {} prefetch threads", r.rect(), r.threads());
    let mut lost_since: Option<Instant> = None;
    let mut follower = crate::rootfollow::RootFollower::new().ok();
    let mut last_poll = Instant::now();
    let mut ctl = Controller::default();
    let mut sum = Summary::default();
    let mut chime = cfg.chime.clone();
    let mut chime_thread: Option<std::thread::JoinHandle<()>> = None;
    r.prebuffer(Duration::from_millis(200));
    let start = Instant::now();
    let mut last_idx: Option<usize> = None;
    let held_n = if looping { u64::MAX } else { len as u64 - 1 };
    let mut dirty = true;
    let mut quit = false;
    let mut deferred: Option<Instant> = None;
    let mut deferred_quit: Option<Instant> = None;
    let mut last_compositor_check = Instant::now();
    let publish_handoff = cfg.socket == std::path::Path::new(crate::DEFAULT_SOCKET) && out.name() != "headless";
    let handoff_busy = std::sync::Arc::new(AtomicBool::new(false));
    let mut last_handoff_save: Option<Instant> = None;
    let mut last_presented: Option<Instant> = None;
    let mut startup_stalls = 0u32;
    while !quit && !TERM.load(Ordering::SeqCst) {
        if let Some(t) = deferred {
            if last_compositor_check.elapsed() >= Duration::from_millis(40) {
                last_compositor_check = Instant::now();
                let compositor = compositor_running();
                if compositor.is_some() || t.elapsed() >= cfg.quit_wait {
                    log!("releasing DRM: {}", compositor.as_deref().map(|c| format!("{c} started")).unwrap_or_else(|| "compositor wait timed out".into()));
                    deferred = None;
                    if ctl.state == State::Running { ctl.state = State::Deactivated; }
                    release_display(out, &mut sum);
                }
            }
        }
        if let Some(t) = deferred_quit {
            if out.lost() || t.elapsed() >= cfg.quit_wait {
                if deferred.take().is_some() { release_display(out, &mut sum); }
                quit = true;
                break;
            }
        }
        let mut timeout_ms: i32 = 250;
        // Every 250 ms, even while holding the last frame: follow switch_root, and notice a vanished
        // card or a real GPU replacing the firmware framebuffer (simpledrm -> amdgpu).
        if last_poll.elapsed() >= Duration::from_millis(250) {
            last_poll = Instant::now();
            if let Some(m) = follower.as_mut().and_then(|f| f.check()) { log!("{m}"); }
            if ctl.state == State::Running { out.poll(); }
        }
        if ctl.state == State::Running && out.lost() {
            // The display vanished (simpledrm unplugged as amdgpu/i915 loads): find the new card.
            let since = *lost_since.get_or_insert_with(Instant::now);
            match out.reopen() {
                Ok(true) => {
                    (w, h) = out.size();
                    log!("resumed on {} {w}x{h} after {:.0} ms", out.describe(), since.elapsed().as_secs_f64() * 1000.0);
                    r = Renderer::new(theme.clone(), w, h, cfg.cache_budget)?;
                    sum.reopened += 1;
                    lost_since = None;
                    dirty = true;
                    timeout_ms = 0;
                }
                Ok(false) | Err(_) => timeout_ms = 50,
            }
            // Keep the chime going even with no picture.
            if let Some(c) = chime.take() { chime_thread = Some(chime::spawn(c)); }
        } else if ctl.state == State::Running {
            let n = (start.elapsed().as_secs_f64() * fps) as u64;
            let idx = theme.frame_for(n);
            if dirty || last_idx != Some(idx) {
                let prog = ctl.progress;
                let px = match r.frame(n.min(held_n), frame_wait) {
                    Ok(Some(px)) => { last_idx = Some(idx); Some(px) }
                    // Late frame: redraw the previous one only if something else changed (progress).
                    Ok(None) => if dirty { r.last() } else { None },
                    Err(e) => { log!("frame {idx}: {e}"); last_idx = Some(idx); if dirty { r.last() } else { None } }
                };
                if let Some(px) = px {
                    match out.render(&mut |c, fresh| r.draw(&px, c, fresh, prog)) {
                        Ok(()) => {
                            sum.frames += 1; dirty = false;
                            let now = Instant::now();
                            if start.elapsed() < Duration::from_secs(3) {
                                if let Some(prev) = last_presented {
                                    let gap = now.duration_since(prev);
                                    if gap >= Duration::from_millis(150) {
                                        startup_stalls += 1;
                                        log!("intro frame gap {:.0} ms at frame {idx}", gap.as_secs_f64() * 1000.0);
                                    }
                                }
                            }
                            last_presented = Some(now);
                        }
                        Err(e) if out.lost() => { log!("render: {e}; looking for a new display"); dirty = true; last_idx = None; }
                        Err(e) => return Err(e),
                    }
                }
                if let Some(c) = chime.take() { chime_thread = Some(chime::spawn(c)); }
            }
            let held = !looping && n + 1 >= len as u64;
            if out.lost() { timeout_ms = 0; }
            else if last_idx != Some(idx) { timeout_ms = 5; }
            else if !held {
                let next = (n + 1) as f64 / fps;
                timeout_ms = ((next - start.elapsed().as_secs_f64()) * 1000.0).ceil().clamp(0.0, 250.0) as i32;
            }
        } else if out.can_detect_handoff() && out.handed_off() {
            log!("compositor owns the CRTC now; exiting");
            sum.handed_off = true;
            break;
        } else {
            animate_released(out, &mut r, &theme, start, &mut last_idx, &mut sum, ctl.progress);
            if out.supports_released_animation() { timeout_ms = 30; }
        }
        // Give GNOME Shell a copy of the splash frame so it can crossfade to the desktop.
        // Encoding runs off the animation thread and starts when the compositor starts.
        if publish_handoff && sum.deactivated && !out.lost()
            && last_handoff_save.map_or(true, |t| t.elapsed() >= Duration::from_secs(2))
            && !handoff_busy.load(Ordering::SeqCst) {
            if let Some(px) = r.last() {
                last_handoff_save = Some(Instant::now());
                let (sw, sh) = out.size();
                let rect = r.rect();
                let bg = crate::scale::xrgb(theme.background);
                let busy = handoff_busy.clone();
                busy.store(true, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let pixels = compose_handoff(&px, rect, sw, sh, bg);
                    if let Err(e) = save_handoff(std::path::Path::new(HANDOFF_FRAME), sw, sh, &pixels) {
                        log!("handoff frame: {e}");
                    }
                    busy.store(false, Ordering::SeqCst);
                });
            }
        }
        if deferred.is_some() { timeout_ms = timeout_ms.min(40); }
        let mut p = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut p, 1, timeout_ms) };
        while let Ok((s, _)) = listener.accept() {
            match serve_one(s, &mut ctl) {
                Effect::None => {}
                Effect::Redraw => dirty = true,
                Effect::Deactivate => {
                    deferred = None;
                    release_display(out, &mut sum);
                }
                Effect::DeactivateLater => {
                    if out.can_defer_handoff() && gnome_display_manager() && compositor_running().is_none() {
                        deferred = Some(Instant::now());
                        last_compositor_check = Instant::now();
                        log!("display manager starting; animation continues until the compositor starts");
                    } else {
                        ctl.state = State::Deactivated;
                        release_display(out, &mut sum);
                    }
                }
                Effect::Quit => {
                    if deferred.is_some() || out.supports_released_animation() {
                        deferred_quit = Some(Instant::now());
                        log!("quit: continuing animation until the compositor paints (up to {:.0} s)", cfg.quit_wait.as_secs_f64());
                    } else {
                        quit = true;
                        break;
                    }
                }
            }
        }
    }
    // The deferred path already waited in the main loop; do not wait a second time.
    let waited_in_main = deferred_quit.is_some();
    if waited_in_main && deferred.take().is_some() {
        release_display(out, &mut sum);
    }
    sum.lost = out.lost();
    if sum.lost && sum.deactivated {
        log!("display already gone at quit; skipping the {:.1} s handoff wait", cfg.quit_wait.as_secs_f64());
    }
    if !waited_in_main && sum.deactivated && !sum.handed_off && !sum.lost && out.can_detect_handoff() {
        // Keep our last frame (dumb buffer) on the CRTC until the compositor's first frame replaces
        // it: if we exit first, the kernel frees the buffer and the screen goes black.
        log!("quit: holding the last frame until the compositor paints (up to {:.0} s)", cfg.quit_wait.as_secs_f64());
        let t = Instant::now();
        while t.elapsed() < cfg.quit_wait && !TERM.load(Ordering::SeqCst) {
            if let Some(m) = follower.as_mut().and_then(|f| f.check()) { log!("{m}"); }
            if out.handed_off() { sum.handed_off = true; log!("compositor painted after {:.1} s; exiting", t.elapsed().as_secs_f64()); break; }
            if out.lost() { sum.lost = true; break; }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    // Whatever ended the wait (compositor painted, timeout, signal, no handoff to wait for): the
    // wait music stops now, the sound cards are released and the mixer is put back.
    chime::stop_wait();
    if !sum.deactivated && !out.lost() {
        out.restore();
        if let Some(k) = kd { k.restore_text(); }
    }
    let _ = std::fs::remove_file(&cfg.socket);
    if let Some(h) = chime_thread {
        // On a signal (shutdown) cut the chime short; otherwise let it finish so this process
        // restores the mixer switches it temporarily unmuted.
        if TERM.load(Ordering::SeqCst) { chime::cancel(); }
        let _ = h.join();
    }
    if startup_stalls > 0 { log!("intro: {startup_stalls} frame gap(s) of 150 ms or more"); }
    log!("exit: {} frames presented, deactivated={}, handed_off={}, display_reopened={}, lost={}", sum.frames, sum.deactivated, sum.handed_off, sum.reopened, sum.lost);
    Ok(sum)
}

/// World-readable copy of the splash frame for the desktop extension's crossfade.
pub const HANDOFF_FRAME: &str = "/run/ammonite-splash-handoff.png";

pub fn compose_handoff(px: &[u32], rect: crate::scale::Rect, w: u32, h: u32, bg: u32) -> Vec<u32> {
    let mut pixels = vec![bg; w as usize * h as usize];
    let mut c = crate::output::Canvas { w, h, stride: w as usize, pixels: &mut pixels };
    c.blit(px, rect.w, rect.h, rect.x, rect.y);
    pixels
}

pub fn save_handoff(path: &std::path::Path, w: u32, h: u32, pixels: &[u32]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension("png.tmp");
    let result = (|| {
        crate::output::write_png(&tmp, w, h, pixels)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&tmp); }
    result
}

#[cfg(test)]
mod handoff_frame_tests {
    use super::*;
    #[test]
    fn handoff_frame_is_a_readable_full_screen_png() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ammonite-handoff-frame-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frame.png");
        let rect = crate::scale::Rect { x: 1, y: 0, w: 2, h: 1 };
        let px = compose_handoff(&[0x00ff0000, 0x0000ff00], rect, 4, 1, 0);
        assert_eq!(px, vec![0, 0x00ff0000, 0x0000ff00, 0]);
        save_handoff(&path, 4, 1, &px).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
        let img = crate::theme::decode_png(&path).unwrap();
        assert_eq!((img.w, img.h), (4, 1));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
