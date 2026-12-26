use ammonite_splash::*;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const USAGE: &str = "usage:
  ammonite-splash [options]                 run the splash
    --theme NAME|DIR      theme (default: $AMMONITE_SPLASH_THEME or 'default')
    --themes-dir DIR      default /usr/share/ammonite-splash/themes
    --socket PATH         default /run/ammonite-splash.sock
    --chime PATH          WAV to play (default: theme's chime, else /usr/share/ammonite-splash/chime.wav)
    --no-chime            stay silent
    --alsa-device DEV     play the chime on this ALSA PCM only (same: --chime-device, or
                          $AMMONITE_SPLASH_CHIME_DEVICE); default: all outputs at once (every
                          analog/USB playback device plus HDMI outputs with a monitor)
    --wait-chime PATH     loop to play after the chime while the desktop starts (default: theme's
                          wait_chime, or $AMMONITE_SPLASH_WAIT_CHIME; empty value = off)
    --no-wait-chime       no wait loop (gong only)
    --wait-keep-pipewire  keep the loop going after PipeWire starts (default: stop then, so
                          WirePlumber can open the sound cards; or $AMMONITE_SPLASH_WAIT_KEEP_PIPEWIRE=1)
    --chime-wait SECS     how long to wait for a sound card (default 25)
    --drm-device PATH     KMS card (default: first /dev/dri/card* with a connected output)
    --device-wait SECS    wait for a KMS card to appear (default 5)
    --fbdev PATH          fbdev fallback (default /dev/fb0)
    --headless            render off-screen (no DRM/root needed)
    --preview-dir DIR     headless + write frame-NNNN.png and handoff-last-frame.png
    --size WxH            headless size (default 1920x1080)
    --preview-max N       max preview PNGs (default 8)
    --kd-graphics         put --vt into KD_GRAPHICS (no fbcon text)
    --vt PATH             default /dev/tty1
    --quit-wait SECS      after deactivate+quit, keep the last frame up until the compositor paints (default 60)
    --daemon              detach (argv0 @ammonite-splash so it survives switch_root)
  ammonite-splash ctl ping|info|status TEXT|progress N|deactivate|quit [--socket PATH]
  ammonite-splash-ctl ...                   same as 'ammonite-splash ctl ...'
  ammonite-splash theme-check NAME|DIR      validate a theme and decode its first and last frame
  ammonite-splash pack DIR [--threshold T] [--keyint N] [--no-deflate] [--keep-alpha] [--keep-dark] [--strip] [--out FILE]
                                            --threshold T: denoise video frames (max error T/255 per
                                            channel; 0 = lossless, the default)
                                            --quantize Q: round colours to multiples of 2^Q (0-4)
                                            pack a theme's frames into DIR/frames.amsa (one sequential
                                            read at boot) and add 'packed' to theme.json; --strip
                                            removes the loose frames and empties the 'frames' list
  ammonite-splash bench NAME|DIR [--size WxH] [--passes N]
                                            measure frame decode and decode+scale+compose ms/frame
  ammonite-splash wav-info FILE             validate a chime WAV
  ammonite-splash --shutdown [options]      CRT power-off (vertical then horizontal collapse to a phosphor dot,
                                            crt-off.wav in sync, then display DPMS Off); run by
                                            ammonite-splash-shutdown.service at poweroff/reboot/halt/kexec
    --headless / --preview-dir DIR / --size WxH (default 1366x768) / --fps N (default 60)
    --frame PNG           picture to collapse when the live scanout is unreadable or black
                          (default: theme dir or /usr/share/ammonite-splash/shutdown/shutdown-desktop.png)
    --sound WAV | --no-sound   default crt-off.wav (same lookup); $AMMONITE_SPLASH_SHUTDOWN_SOUND=no
    --alsa-device DEV     one ALSA device instead of all outputs
    --drm-device PATH     KMS card
    --no-dpms             leave the display on (black); $AMMONITE_SPLASH_SHUTDOWN_DPMS=no
    --no-hold             do not keep DRM master in an @ammonite-splash holder until power-off
    --hold-secs N         holder gives up after N s (default 120)
    --no-silence          do not silence printk / systemd status / set KD_GRAPHICS on the foreground VT
    --deadline SECS       total time limit (default 4; the unit's TimeoutStartSec is 5)
    --force               run even though the system is not shutting down (testing on a free VT)
  ammonite-splash --shutdown-quiet [--force]  printk console level 0 + systemd status off (start of shutdown)";

fn die(msg: &str) -> ! { eprintln!("ammonite-splash: {msg}"); std::process::exit(1) }

fn take(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let i = args.iter().position(|a| a == flag)?;
    if i + 1 >= args.len() { die(&format!("{flag} needs a value")); }
    let v = args.remove(i + 1);
    args.remove(i);
    Some(v)
}
fn has(args: &mut Vec<String>, flag: &str) -> bool {
    match args.iter().position(|a| a == flag) { Some(i) => { args.remove(i); true } None => false }
}
/// Decoded-frame cache: 96 MiB, up to 256 MiB when at least eight times that is free, so a looping
/// tail (48 frames at 1366x768 is about 200 MiB) is decoded once and then replayed from memory.
fn cache_budget() -> usize {
    let avail_kb = std::fs::read_to_string("/proc/meminfo").ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<usize>().ok()))
        .unwrap_or(0);
    (avail_kb * 1024 / 8).clamp(96 << 20, 256 << 20)
}

fn secs(v: Option<String>, d: f64) -> Duration {
    Duration::from_secs_f64(v.map(|s| s.parse::<f64>().unwrap_or_else(|_| die(&format!("bad seconds {s:?}")))).unwrap_or(d).max(0.0))
}

fn ctl(mut args: Vec<String>) -> ! {
    let sock = take(&mut args, "--socket").unwrap_or_else(|| DEFAULT_SOCKET.into());
    if args.is_empty() { die(USAGE); }
    let mut command = args.join(" ");
    let mut reply = ipc::request(Path::new(&sock), &command, Duration::from_secs(5));
    // An older initrd splash may still be running if the initrd was not rebuilt.
    if command == "deactivate-later" && matches!(&reply, Ok(r) if r.starts_with("err")) {
        command = "deactivate".into();
        reply = ipc::request(Path::new(&sock), &command, Duration::from_secs(5));
    }
    match reply {
        Ok(r) => { println!("{r}"); std::process::exit(if r.starts_with("ok") { 0 } else { 1 }) }
        Err(e) => die(&e),
    }
}

fn pack_cmd(mut args: Vec<String>) {
    let keyint: u32 = take(&mut args, "--keyint").map(|s| s.parse().unwrap_or_else(|_| die("bad --keyint"))).unwrap_or(30);
    let no_deflate = has(&mut args, "--no-deflate");
    let threshold: u8 = take(&mut args, "--threshold").map(|s| s.parse().unwrap_or_else(|_| die("bad --threshold (0-255)"))).unwrap_or(0);
    let strip = has(&mut args, "--strip");
    let keep_dark = has(&mut args, "--keep-dark");
    let keep_alpha = has(&mut args, "--keep-alpha");
    let quant: u8 = take(&mut args, "--quantize").map(|s| s.parse().unwrap_or_else(|_| die("bad --quantize (0-4)"))).unwrap_or(0).min(4);
    let out_name = take(&mut args, "--out").unwrap_or_else(|| "frames.amsa".into());
    let dir = PathBuf::from(args.first().unwrap_or_else(|| die("pack DIR")));
    let json_path = dir.join("theme.json");
    let json = std::fs::read_to_string(&json_path).unwrap_or_else(|e| die(&format!("{}: {e}", json_path.display())));
    let mut t = theme::Theme::from_json(&json, &dir).unwrap_or_else(|e| die(&e));
    if t.frames.is_empty() { die("theme.json lists no loose frames to pack"); }
    t.packed = None;
    let t0 = std::time::Instant::now();
    let first = t.load_frame(0).unwrap_or_else(|e| die(&e));
    let opaque = !keep_alpha && first.rgba.chunks_exact(4).all(|p| p[3] == 255);
    let mut enc = pack::Encoder::with_options(first.w, first.h, keyint, !no_deflate, threshold, opaque);
    enc.quant_bits = quant;
    enc.keep_dark = keep_dark;
    if t.looping() && t.loop_begin() > 0 { enc.force_key = Some(t.loop_begin() as u32); }
    // Worst-case per-channel error: the denoise threshold or half a quantization step.
    let max_err = threshold.max(if quant > 0 { 1u8 << (quant - 1) } else { 0 });
    let mut raw = 0usize;
    for i in 0..t.frames.len() {
        let img = if i == 0 { first.clone() } else { t.load_frame(i).unwrap_or_else(|e| die(&e)) };
        if (img.w, img.h) != (first.w, first.h) { die(&format!("frame {i} is {}x{}, frame 0 is {}x{}", img.w, img.h, first.w, first.h)); }
        raw += img.rgba.len();
        enc.push(&img.rgba).unwrap_or_else(|e| die(&format!("{e}{}", if opaque { " (rerun with --keep-alpha)" } else { "" })));
    }
    let bytes = enc.finish();
    let out = dir.join(&out_name);
    let tmp = dir.join(format!(".{out_name}.tmp"));
    std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &out)).unwrap_or_else(|e| die(&format!("{}: {e}", out.display())));
    // Verify by decoding every frame back before touching theme.json or deleting anything.
    let p = pack::Packed::read(&out).unwrap_or_else(|e| die(&e));
    for i in 0..t.frames.len() {
        let d = pack::rgba_to_words(&p.frame_rgba(i).unwrap_or_else(|e| die(&e)));
        let s = pack::rgba_to_words(&t.load_frame(i).unwrap_or_else(|e| die(&e)).rgba);
        let err = d.iter().zip(&s).map(|(a, b)| pack::max_channel_diff(*a, *b)).max().unwrap_or(0);
        if d.len() != s.len() || err > max_err { die(&format!("verify failed at frame {i}: max error {err} > {max_err}")); }
    }
    let mut v: serde_json::Value = serde_json::from_str(&json).unwrap_or_else(|e| die(&e.to_string()));
    v["packed"] = serde_json::Value::String(out_name.clone());
    if strip {
        for f in &t.frames { let _ = std::fs::remove_file(f); }
        for f in &t.frames { if let Some(d) = f.parent() { let _ = std::fs::remove_dir(d); } }
        v["frames"] = serde_json::Value::Array(Vec::new());
    }
    let s = serde_json::to_string_pretty(&v).unwrap_or_else(|e| die(&e.to_string()));
    std::fs::write(&json_path, s + "
").unwrap_or_else(|e| die(&format!("{}: {e}", json_path.display())));
    println!("ok packed {} frames {}x{} -> {} ({} bytes, {:.2} MiB; raw {:.1} MiB, {:.0}x smaller; key every {keyint}; threshold {threshold}, quantize {quant}; max error {max_err}/255; verified; {:.1} s){}",
        t.frames.len(), first.w, first.h, out.display(), bytes.len(), bytes.len() as f64 / 1048576.0, raw as f64 / 1048576.0,
        raw as f64 / bytes.len() as f64, t0.elapsed().as_secs_f64(), if strip { "; loose frames removed" } else { "" });
}

fn bench_cmd(mut args: Vec<String>) {
    let td = take(&mut args, "--themes-dir").unwrap_or_else(|| DEFAULT_THEMES_DIR.into());
    let size = take(&mut args, "--size").unwrap_or_else(|| "2560x1440".into());
    let passes: u32 = take(&mut args, "--passes").map(|s| s.parse().unwrap_or_else(|_| die("bad --passes"))).unwrap_or(3);
    let (sw, sh): (u32, u32) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or_else(|| die("bad --size"));
    let name = args.first().cloned().unwrap_or_else(|| "default".into());
    let dir = theme::resolve(&name, Path::new(&td));
    let t0 = std::time::Instant::now();
    let t = theme::Theme::load(&dir).unwrap_or_else(|e| die(&e));
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let n = t.len();
    let mut dec = f64::MAX;
    let mut img0 = None;
    for _ in 0..passes {
        let t1 = std::time::Instant::now();
        for i in 0..n { let im = t.load_frame(i).unwrap_or_else(|e| die(&e)); if img0.is_none() { img0 = Some((im.w, im.h)); } }
        dec = dec.min(t1.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }
    let (iw, ih) = img0.unwrap();
    let m = &t.manifest;
    let rect = scale::fit_rect(iw, ih, sw, sh, m.fit, m.max_fraction, m.max_scale);
    let mut canvas = vec![0u32; sw as usize * sh as usize];
    let t2 = std::time::Instant::now();
    for i in 0..n {
        let im = t.load_frame(i).unwrap_or_else(|e| die(&e));
        let px = scale::compose_xrgb(&scale::scale_bilinear(&scale::premultiply(&im.rgba), im.w, im.h, rect.w, rect.h), t.background);
        output::Canvas { w: sw, h: sh, stride: sw as usize, pixels: &mut canvas }.blit(&px, rect.w, rect.h, rect.x, rect.y);
    }
    let full = t2.elapsed().as_secs_f64() * 1000.0 / n as f64;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1)).clamp(1, 4);
    println!("ok {}: {} frames {iw}x{ih} ({}), load {load_ms:.1} ms", dir.display(), n,
        t.packed.as_ref().map_or("loose frames".to_string(), |p| format!("packed, {} bytes in RAM", p.data_len())));
    println!("  decode only:                 {dec:.3} ms/frame ({:.0} fps, best of {passes} sequential passes)", 1000.0 / dec);
    println!("  decode+scale+compose+blit:   {full:.2} ms/frame to {}x{} on {sw}x{sh} ({:.0} fps on 1 thread, ~{:.0} fps on the {threads} prefetch threads)",
        rect.w, rect.h, 1000.0 / full, 1000.0 * threads as f64 / full);
}

fn shutdown_cmd(mut args: Vec<String>) {
    let env_no = |k: &str| std::env::var(k).map(|v| matches!(v.trim(), "0" | "no" | "false" | "off")).unwrap_or(false);
    let td = take(&mut args, "--themes-dir").unwrap_or_else(|| DEFAULT_THEMES_DIR.into());
    let theme_name = take(&mut args, "--theme").or_else(|| std::env::var("AMMONITE_SPLASH_THEME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "default".into());
    let tdir = theme::resolve(&theme_name, Path::new(&td));
    let preview = take(&mut args, "--preview-dir").map(PathBuf::from);
    let headless = has(&mut args, "--headless") || preview.is_some();
    let size = take(&mut args, "--size").unwrap_or_else(|| "1366x768".into());
    let fps: u32 = take(&mut args, "--fps").map(|s| s.parse().unwrap_or_else(|_| die("bad --fps"))).unwrap_or(60).clamp(1, 240);
    let frame = take(&mut args, "--frame").map(PathBuf::from).or_else(|| shutdown::asset(&tdir, shutdown::FRAME_NAME));
    let no_sound = has(&mut args, "--no-sound") || env_no("AMMONITE_SPLASH_SHUTDOWN_SOUND");
    let sound_arg = take(&mut args, "--sound").map(PathBuf::from);
    let sound = if no_sound { None } else { sound_arg.or_else(|| shutdown::asset(&tdir, shutdown::SOUND_NAME)) };
    let alsa = take(&mut args, "--alsa-device").or_else(|| std::env::var("AMMONITE_SPLASH_CHIME_DEVICE").ok().filter(|s| !s.is_empty()));
    let drm_device = take(&mut args, "--drm-device").map(PathBuf::from);
    let dpms = !(has(&mut args, "--no-dpms") || env_no("AMMONITE_SPLASH_SHUTDOWN_DPMS"));
    let hold = !has(&mut args, "--no-hold");
    let hold_secs: u64 = take(&mut args, "--hold-secs").map(|s| s.parse().unwrap_or_else(|_| die("bad --hold-secs"))).unwrap_or(120);
    let silence = !has(&mut args, "--no-silence");
    let force = has(&mut args, "--force");
    let deadline = secs(take(&mut args, "--deadline"), 4.0);
    if let Some(a) = args.first() { die(&format!("unknown argument {a:?}\n{USAGE}")); }
    let headless = if headless {
        Some(size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or_else(|| die("bad --size")))
    } else { None };
    let o = shutdown::Opts { drm_device, frame, sound, alsa, dpms, hold, hold_secs, silence, force, deadline, headless, preview, fps };
    if let Err(e) = shutdown::run(o) { die(&e); }
}

fn main() {
    let argv0: OsString = std::env::args_os().next().unwrap_or_default();
    let a0 = argv0.to_string_lossy().to_string();
    let base = a0.rsplit('/').next().unwrap_or("").trim_start_matches('@').to_string();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if base == "ammonite-splash-ctl" { ctl(args); }
    match args.first().map(String::as_str) {
        Some("ctl") => { args.remove(0); ctl(args) }
        Some("-h") | Some("--help") => { println!("{USAGE}"); return; }
        Some("--version") => { println!("ammonite-splash {}", env!("CARGO_PKG_VERSION")); return; }
        Some("wav-info") => {
            let p = args.get(1).unwrap_or_else(|| die("wav-info FILE"));
            match wav::load(Path::new(p)) {
                Ok(w) => { println!("ok {} ch, {} Hz, 16-bit, {} frames, {:.2} s", w.channels, w.rate, w.frames(), w.duration_secs()); return; }
                Err(e) => die(&e),
            }
        }
        Some("--shutdown") | Some("shutdown") => { args.remove(0); shutdown_cmd(args); return; }
        Some("--shutdown-quiet") => {
            args.remove(0);
            let force = has(&mut args, "--force");
            if let Err(e) = shutdown::quiet_cmd(force) { die(&e); }
            return;
        }
        Some("--shutdown-hold") => {
            let fd: i32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(shutdown::HOLD_FD);
            let s: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(120);
            shutdown::hold(fd, s);
        }
        Some("pack") => { args.remove(0); pack_cmd(args); return; }
        Some("bench") => { args.remove(0); bench_cmd(args); return; }
        Some("theme-check") => {
            let td = take(&mut args, "--themes-dir").unwrap_or_else(|| DEFAULT_THEMES_DIR.into());
            let name = args.get(1).cloned().unwrap_or_else(|| "default".into());
            let dir = theme::resolve(&name, Path::new(&td));
            let t = theme::Theme::load(&dir).unwrap_or_else(|e| die(&e));
            let img = t.load_frame(0).unwrap_or_else(|e| die(&e));
            let last = t.load_frame(t.len() - 1).unwrap_or_else(|e| die(&e));
            let src = match &t.packed {
                Some(p) => format!("packed {} ({} bytes, key every {})", t.manifest.packed.as_deref().unwrap_or("?"), p.data_len(), p.keyint),
                None => "loose frames".into(),
            };
            println!("ok {}: {} frames {}x{} @ {} fps, loop={}, fit={:?}, {src}, chime={}", dir.display(), t.len(), img.w, img.h,
                t.manifest.fps, t.manifest.looping, t.manifest.fit,
                t.chime_path().map(|p| p.display().to_string()).unwrap_or_else(|| "-".into()));
            let _ = last;
            return;
        }
        _ => {}
    }

    let daemon = has(&mut args, "--daemon");
    let initrd = std::env::var("AMMONITE_SPLASH_INITRD").map_or(false, |v| v == "1");
    if (daemon || initrd) && !a0.starts_with('@') {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/ammonite-splash"));
        let mut c = std::process::Command::new(&exe);
        c.arg0("@ammonite-splash").args(&args);
        if daemon {
            let sock = args.iter().position(|a| a == "--socket").and_then(|i| args.get(i + 1).cloned()).unwrap_or_else(|| DEFAULT_SOCKET.into());
            // SAFETY: setsid() is async-signal-safe.
            unsafe { c.pre_exec(|| { libc::setsid(); Ok(()) }); }
            c.stdin(std::process::Stdio::null());
            let mut child = c.spawn().unwrap_or_else(|e| die(&format!("spawn: {e}")));
            for _ in 0..100 {
                if ipc::request(Path::new(&sock), "ping", Duration::from_millis(200)).is_ok() { return; }
                if let Ok(Some(st)) = child.try_wait() { die(&format!("splash exited early: {st}")); }
                std::thread::sleep(Duration::from_millis(30));
            }
            return; // still starting (e.g. waiting for a KMS device); leave it running
        }
        die(&format!("exec: {}", c.exec()));
    }

    let themes_dir = take(&mut args, "--themes-dir").unwrap_or_else(|| DEFAULT_THEMES_DIR.into());
    let theme_name = take(&mut args, "--theme").or_else(|| std::env::var("AMMONITE_SPLASH_THEME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "default".into());
    let socket = PathBuf::from(take(&mut args, "--socket").unwrap_or_else(|| DEFAULT_SOCKET.into()));
    let chime_arg = take(&mut args, "--chime");
    let no_chime = has(&mut args, "--no-chime");
    let alsa = take(&mut args, "--alsa-device").or_else(|| take(&mut args, "--chime-device"))
        .or_else(|| std::env::var("AMMONITE_SPLASH_CHIME_DEVICE").ok().filter(|s| !s.is_empty()));
    let chime_wait = secs(take(&mut args, "--chime-wait"), 25.0);
    let wait_chime_arg = take(&mut args, "--wait-chime");
    let no_wait_chime = has(&mut args, "--no-wait-chime");
    let keep_pw = has(&mut args, "--wait-keep-pipewire")
        || std::env::var("AMMONITE_SPLASH_WAIT_KEEP_PIPEWIRE").map(|v| matches!(v.trim(), "1" | "yes" | "true" | "on")).unwrap_or(false);
    let drm_dev = take(&mut args, "--drm-device");
    let dev_wait = secs(take(&mut args, "--device-wait"), 5.0);
    let fbdev = take(&mut args, "--fbdev").unwrap_or_else(|| "/dev/fb0".into());
    let preview = take(&mut args, "--preview-dir").map(PathBuf::from);
    let headless = has(&mut args, "--headless") || preview.is_some();
    let size = take(&mut args, "--size").unwrap_or_else(|| "1920x1080".into());
    let preview_max: usize = take(&mut args, "--preview-max").map(|s| s.parse().unwrap_or_else(|_| die("bad --preview-max"))).unwrap_or(8);
    let kd_graphics = has(&mut args, "--kd-graphics");
    let vt = take(&mut args, "--vt").unwrap_or_else(|| "/dev/tty1".into());
    let quit_wait = secs(take(&mut args, "--quit-wait"), 60.0);
    if let Some(a) = args.first() { die(&format!("unknown argument {a:?}\n{USAGE}")); }

    let dir = theme::resolve(&theme_name, Path::new(&themes_dir));
    let theme = theme::Theme::load(&dir).unwrap_or_else(|e| die(&e));
    let chime = if no_chime { None } else {
        chime_arg.map(PathBuf::from).or_else(|| theme.chime_path())
            .or_else(|| Some(PathBuf::from(DEFAULT_CHIME)).filter(|p| p.is_file()))
            .map(|path| {
                // --no-wait-chime, an empty --wait-chime or an empty $AMMONITE_SPLASH_WAIT_CHIME turn the loop off.
                let env = std::env::var("AMMONITE_SPLASH_WAIT_CHIME").ok();
                let wait_chime = if no_wait_chime { None } else {
                    match (wait_chime_arg.as_deref(), env.as_deref()) {
                        (Some(""), _) => None,
                        (Some(p), _) => Some(PathBuf::from(p)),
                        (None, Some("")) => None,
                        (None, Some(p)) => Some(PathBuf::from(p)),
                        (None, None) => theme.wait_chime_path(),
                    }
                };
                chime::ChimeOpts { path, device: alsa, wait: chime_wait, wait_chime, wait_stop_on_pipewire: !keep_pw }
            })
    };

    server::install_signal_handlers();
    let kd = if kd_graphics && !headless {
        match vt::KdGuard::enter(Path::new(&vt)) { Ok(k) => Some(k), Err(e) => { log!("{e}"); None } }
    } else { None };
    let mut out: Box<dyn output::Output> = if headless {
        let (w, h) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or_else(|| die("bad --size"));
        Box::new(output::HeadlessOutput::new(w, h, preview, preview_max).unwrap_or_else(|e| die(&e)))
    } else {
        match drm::DrmOutput::open(drm_dev.as_deref().map(Path::new), dev_wait) {
            Ok(d) => { log!("using {}", d.device().display()); Box::new(d) }
            Err(e) => {
                log!("DRM unavailable ({e}); trying {fbdev}");
                Box::new(fbdev::FbOutput::open(Path::new(&fbdev)).unwrap_or_else(|e2| die(&e2)))
            }
        }
    };
    let cfg = server::Config { socket, chime, quit_wait, cache_budget: cache_budget() };
    if let Err(e) = server::run(theme, out.as_mut(), &cfg, kd.as_ref()) { die(&e); }
}
