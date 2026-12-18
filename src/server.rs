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
    let start = Instant::now();
    let mut last_idx: Option<usize> = None;
    let held_n = if looping { u64::MAX } else { len as u64 - 1 };
    let mut dirty = true;
    let mut quit = false;
    while !quit && !TERM.load(Ordering::SeqCst) {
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
                        Ok(()) => { sum.frames += 1; dirty = false; }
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
        }
        let mut p = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut p, 1, timeout_ms) };
        while let Ok((s, _)) = listener.accept() {
            match serve_one(s, &mut ctl) {
                Effect::None => {}
                Effect::Redraw => dirty = true,
                Effect::Deactivate => {
                    sum.deactivated = true;
                    match out.deactivate() { Ok(()) => log!("deactivated: last frame left on screen ({} output released)", out.name()), Err(e) => log!("deactivate: {e}") }
                }
                Effect::Quit => { quit = true; break; }
            }
        }
    }
    sum.lost = out.lost();
    if sum.lost && sum.deactivated {
        log!("display already gone at quit; skipping the {:.1} s handoff wait", cfg.quit_wait.as_secs_f64());
    }
    if sum.deactivated && !sum.handed_off && !sum.lost && out.can_detect_handoff() {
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
    log!("exit: {} frames presented, deactivated={}, handed_off={}, display_reopened={}, lost={}", sum.frames, sum.deactivated, sum.handed_off, sum.reopened, sum.lost);
    Ok(sum)
}
