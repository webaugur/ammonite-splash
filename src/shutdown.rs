//! ammonite-splash --shutdown: CRT power-off at the very end of poweroff / reboot / halt / kexec.
//!
//! Runs from ammonite-splash-shutdown.service, after the display manager and user sessions have stopped
//! (so their DRM master is gone). Sequence: console silenced (printk level 0, systemd status off,
//! KD_GRAPHICS on the foreground VT) -> crt-off.wav starts on every sound card -> the CRT collapse is
//! drawn in sync -> black -> wait for the transformer thunk to finish -> connector DPMS Off -> a tiny
//! holder process (argv0 "@", run from a memfd) keeps the DRM fd and master so the kernel's fbdev
//! console can never repaint or power the display back on before the machine powers off.
use crate::output::{Canvas, HeadlessOutput, Output};
use crate::{chime, crt, drm, log, scale, theme, vt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub const SHUTDOWN_DIR: &str = "/usr/share/ammonite-splash/shutdown";
pub const SOUND_NAME: &str = "crt-off.wav";
pub const FRAME_NAME: &str = "shutdown-desktop.png";
/// Written by ammonite-splash-crt-session once it has collapsed the live desktop to black.
pub const SESSION_CRT_DONE: &str = "/run/ammonite-crt/done";
/// fd number the DRM device has in the holder process.
pub const HOLD_FD: i32 = 100;

pub struct Opts {
    pub drm_device: Option<PathBuf>,
    pub frame: Option<PathBuf>,
    pub sound: Option<PathBuf>,
    pub alsa: Option<String>,
    pub dpms: bool,
    pub hold: bool,
    pub hold_secs: u64,
    pub silence: bool,
    pub force: bool,
    pub deadline: Duration,
    pub headless: Option<(u32, u32)>,
    pub preview: Option<PathBuf>,
    pub fps: u32,
}

/// theme_dir/name, else /usr/share/ammonite-splash/shutdown/name.
pub fn asset(theme_dir: &Path, name: &str) -> Option<PathBuf> {
    [theme_dir.join(name), Path::new(SHUTDOWN_DIR).join(name)].into_iter().find(|p| p.is_file())
}

/// systemctl is-system-running says "stopping" (we are inside a shutdown transaction).
pub fn system_stopping() -> bool {
    use std::process::{Command, Stdio};
    // #15: on 2026-12-25 the shutdown quiet service timed out after 2 s. Bound the query so a busy
    // systemd cannot stall shutdown; if it does not answer, trust only our own shutdown service cgroups.
    let child = Command::new("systemctl").arg("is-system-running").stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    if let Ok(mut c) = child {
        let t = Instant::now();
        loop {
            match c.try_wait() {
                Ok(Some(_)) => {
                    return c.wait_with_output().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "stopping").unwrap_or(false);
                }
                Ok(None) if t.elapsed() < Duration::from_millis(1000) => std::thread::sleep(Duration::from_millis(20)),
                _ => { let _ = c.kill(); let _ = c.wait(); break; }
            }
        }
    }
    std::fs::read_to_string("/proc/self/cgroup").map(|s| shutdown_cgroup(&s)).unwrap_or(false)
}

fn shutdown_cgroup(s: &str) -> bool {
    s.lines().any(|l| l.ends_with("/system.slice/ammonite-splash-shutdown.service")
        || l.ends_with("/system.slice/ammonite-splash-shutdown-quiet.service"))
}

/// /proc/sys/kernel/printk contents with console_loglevel 0: no kernel message reaches the console
/// (not even KERN_EMERG "reboot: Power down"; a panic still forces its output).
pub fn printk_silenced(cur: &str) -> String {
    let mut f: Vec<&str> = cur.split_whitespace().collect();
    if f.is_empty() { return "0".into(); }
    f[0] = "0";
    f.join(" ")
}

/// Silence the console for the rest of this shutdown. Nothing here survives a reboot.
pub fn quiet_console() {
    vt::hide_cursor(None);
    match std::fs::read_to_string("/proc/sys/kernel/printk") {
        Ok(cur) => if let Err(e) = std::fs::write("/proc/sys/kernel/printk", printk_silenced(&cur)) { log!("printk: {e}"); },
        Err(e) => log!("printk: {e}"),
    }
    // SIGRTMIN+21 to PID 1 = systemd.show_status=no (systemd(1), "Signals").
    // SAFETY: sending a signal to PID 1.
    if unsafe { libc::kill(1, libc::SIGRTMIN() + 21) } != 0 { log!("status off: {}", std::io::Error::last_os_error()); }
}

/// --shutdown-quiet (ammonite-splash-shutdown-quiet.service, the moment shutdown starts).
pub fn quiet_cmd(force: bool) -> Result<(), String> {
    // The packaged quiet unit only runs at shutdown; silencing the console needs no query to PID 1.
    let own = std::fs::read_to_string("/proc/self/cgroup")
        .map(|s| s.lines().any(|l| l.ends_with("/system.slice/ammonite-splash-shutdown-quiet.service"))).unwrap_or(false);
    if own { quiet_console(); return Ok(()); }
    if !force && !system_stopping() { return Err("the system is not shutting down (use --force to test)".into()); }
    quiet_console();
    Ok(())
}

/// Dim teal phosphor gradient, used only if neither a scanout capture nor the fallback frame is there.
pub fn synthetic(w: u32, h: u32) -> Vec<u32> {
    (0..w * h).map(|i| { let (x, y) = (i % w, i / w); (12 << 16) | ((40 + 60 * y / h.max(1)) << 8) | (50 + 40 * x / w.max(1)) }).collect()
}

/// What to collapse: the live scanout if it is a readable, non-black picture, else the fallback desktop
/// frame (Wild Potato Clan desktop), else a synthetic one. Never pure black, so the collapse always shows.
pub fn picture(captured: Option<Vec<u32>>, frame: Option<&Path>, w: u32, h: u32) -> (crt::Picture, &'static str) {
    if let Some(px) = captured {
        if px.len() == (w * h) as usize && !crt::mostly_black(&px) { return (crt::Picture::from_xrgb(&px, w, h), "captured scanout"); }
    }
    if let Some(p) = frame {
        match theme::decode_png(p) {
            Ok(img) => {
                let s = scale::scale_bilinear(&scale::premultiply(&img.rgba), img.w, img.h, w, h);
                return (crt::Picture::from_xrgb(&scale::compose_xrgb(&s, [0, 0, 0]), w, h), "fallback desktop frame");
            }
            Err(e) => log!("{e}"),
        }
    }
    (crt::Picture::from_xrgb(&synthetic(w, h), w, h), "synthetic phosphor frame")
}

fn run_headless(o: &Opts, w: u32, h: u32) -> Result<(), String> {
    let n = crt::frame_count(o.fps);
    let mut out = HeadlessOutput::new(w, h, o.preview.clone(), n)?;
    let (pic, src) = picture(None, o.frame.as_deref(), w, h);
    for i in 0..n {
        let t = i as f32 / o.fps as f32;
        out.render(&mut |c: &mut Canvas, _| crt::render(&pic, t, c))?;
    }
    println!("ok CRT off: {n} frames {w}x{h} @ {} fps ({:.0} ms + black), source: {src}{}", o.fps, crt::TOTAL * 1000.0,
        o.preview.as_ref().map(|p| format!(", PNGs in {}", p.display())).unwrap_or_default());
    Ok(())
}

pub fn run(o: Opts) -> Result<(), String> {
    if let Some((w, h)) = o.headless { return run_headless(&o, w, h); }
    if !o.force && !system_stopping() {
        return Err("the system is not shutting down; not touching the display (use --force on a free VT to test)".into());
    }
    // 0.1.13: the session CRT (ammonite-splash-crt-session, started at logind PrepareForShutdown while the
    // desktop was still on screen) already collapsed the live screen to black. Do not replay the collapse
    // here in text mode: keep that black, then DPMS off and hold DRM master as before.
    let session_crt = Path::new(SESSION_CRT_DONE).exists();
    if session_crt { log!("session CRT already played before the compositor exited; keeping black (no second collapse)"); }
    let t0 = Instant::now();
    if o.silence {
        quiet_console();
        // Text written to the console after this is never drawn: fbcon skips VTs in KD_GRAPHICS, also
        // when its deferred takeover happens later. Deliberately never switched back (power is going off).
        match vt::KdGuard::enter(Path::new("/dev/tty0")) { Ok(k) => std::mem::forget(k), Err(e) => log!("{e}") }
    }
    let mut out = drm::DrmOutput::open(o.drm_device.as_deref(), Duration::from_secs(1))?;
    let (w, h) = out.size();
    let captured = out.capture_scanout();
    let (pic, src) = if session_crt { (crt::Picture::from_xrgb(&vec![0; (w * h) as usize], w, h), "black (session CRT already played)") }
        else { picture(captured, o.frame.as_deref(), w, h) };
    let snd = if session_crt { None } else { o.sound.clone().filter(|p| p.is_file()).map(|p| chime::play_now(p, o.alsa.clone())) };
    if let Some(s) = &snd {
        // Start the picture the moment the first samples go out (cards are already probed at shutdown).
        let t = Instant::now();
        while !chime::PLAYING.load(Ordering::SeqCst) && !s.is_finished() && t.elapsed() < Duration::from_millis(700) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let ta = Instant::now();
    let mut frames = 0u32;
    loop {
        let t = ta.elapsed().as_secs_f32();
        out.render(&mut |c: &mut Canvas, _| crt::render(&pic, t, c))?;
        frames += 1;
        if t >= crt::TOTAL { break; }
        if !out.vsync() { std::thread::sleep(Duration::from_millis(16)); }
    }
    let _ = out.render(&mut |c: &mut Canvas, _| c.fill(0));
    log!("CRT off: {frames} frames on {} {w}x{h} from {src} in {:.0} ms", out.describe(), ta.elapsed().as_secs_f64() * 1000.0);
    if let Some(s) = snd {
        // Let the transformer thunk ring out (HDMI audio dies with the display), bounded by the deadline.
        while !s.is_finished() && t0.elapsed() < o.deadline { std::thread::sleep(Duration::from_millis(10)); }
        if !s.is_finished() { log!("sound still playing at the {:?} deadline; going dark anyway", o.deadline); }
    }
    if o.dpms {
        match out.dpms_off() { Ok(how) => log!("display powered off ({how})"), Err(e) => log!("display off failed: {e}") }
    }
    if o.hold {
        match spawn_holder(out.raw_fd(), o.hold_secs) {
            Ok(pid) => log!("pid {pid} (@ammonite-splash) holds DRM master until power-off (max {} s)", o.hold_secs),
            Err(e) => log!("holder: {e}; the display may come back on (black) when we exit"),
        }
    }
    Ok(())
}

/// Re-exec ourselves from a memfd as "@ammonite-splash --shutdown-hold 100 SECS" with the DRM fd as fd 100.
/// "@" (root) = skipped by systemd-shutdown's final kill; running from a memfd (not /oldroot) and holding
/// only /dev files = also left alone by dracut's shutdown killall_proc_mountpoint /oldroot.
pub fn spawn_holder(drm_fd: i32, secs: u64) -> Result<u32, String> {
    use std::io::Write;
    use std::os::unix::io::FromRawFd;
    let exe = std::fs::read("/proc/self/exe").map_err(|e| format!("/proc/self/exe: {e}"))?;
    let name = std::ffi::CString::new("ammonite-splash-hold").unwrap();
    // SAFETY: memfd_create with a valid C string; we own the returned fd.
    let mfd = unsafe { libc::memfd_create(name.as_ptr(), 0) };
    if mfd < 0 { return Err(format!("memfd_create: {}", std::io::Error::last_os_error())); }
    // SAFETY: mfd is a fresh fd we own.
    let mut f = unsafe { std::fs::File::from_raw_fd(mfd) };
    f.write_all(&exe).map_err(|e| format!("memfd write: {e}"))?;
    // execve() refuses a file that is open for writing (ETXTBSY): reopen read-only (inheritable), close the rw fd.
    let p = std::ffi::CString::new(format!("/proc/self/fd/{mfd}")).unwrap();
    // SAFETY: open() on a valid path.
    let ro = unsafe { libc::open(p.as_ptr(), libc::O_RDONLY) };
    drop(f);
    if ro < 0 { return Err(format!("reopen memfd: {}", std::io::Error::last_os_error())); }
    let mut c = std::process::Command::new(format!("/proc/self/fd/{ro}"));
    c.arg0("@ammonite-splash").args(["--shutdown-hold", &HOLD_FD.to_string(), &secs.to_string()])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        c.pre_exec(move || {
            libc::setsid();
            for s in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] { libc::signal(s, libc::SIG_IGN); }
            if drm_fd == HOLD_FD { libc::fcntl(HOLD_FD, libc::F_SETFD, 0); }
            else if libc::dup2(drm_fd, HOLD_FD) < 0 { return Err(std::io::Error::last_os_error()); }
            Ok(())
        });
    }
    let child = c.spawn().map_err(|e| format!("spawn: {e}"));
    // SAFETY: closing our own fd.
    unsafe { libc::close(ro) };
    Ok(child?.id())
}

/// --shutdown-hold FD SECS: keep the DRM fd (and master) open until power-off; give up after SECS so a
/// shutdown that never completes cannot leave the display dark and the GPU locked forever.
pub fn hold(fd: i32, secs: u64) -> ! {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end { std::thread::sleep(Duration::from_millis(500)); }
    // SAFETY: closing the inherited fd.
    unsafe { libc::close(fd) };
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn printk_level_zero_keeps_other_fields() {
        assert_eq!(printk_silenced("4\t4\t1\t7\n"), "0 4 1 7");
        assert_eq!(printk_silenced("7 4 1 7"), "0 4 1 7");
        assert_eq!(printk_silenced(""), "0");
    }
    #[test]
    fn picture_never_collapses_black() {
        let (w, h) = (32, 18);
        let (_, src) = picture(Some(vec![0; 32 * 18]), None, w, h);
        assert_eq!(src, "synthetic phosphor frame");
        let (_, src) = picture(Some(vec![0x406080; 32 * 18]), None, w, h);
        assert_eq!(src, "captured scanout");
        let (_, src) = picture(Some(vec![0x406080; 10]), None, w, h);
        assert_eq!(src, "synthetic phosphor frame", "wrong-size capture ignored");
        assert!(!crt::mostly_black(&synthetic(w, h)));
    }
    #[test]
    fn asset_lookup_prefers_theme_dir() {
        let d = std::env::temp_dir().join(format!("amsa-shutdown-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(SOUND_NAME), b"x").unwrap();
        assert_eq!(asset(&d, SOUND_NAME), Some(d.join(SOUND_NAME)));
        assert!(asset(&d, "no-such-file.wav").map_or(true, |p| p.starts_with(SHUTDOWN_DIR)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
