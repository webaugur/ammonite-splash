//! End-to-end: real server + real Unix socket + headless output.
use ammonite_splash::{ipc, output, output::HeadlessOutput, server, theme::Theme};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ammonite-splash-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("frames")).unwrap();
    d
}

fn write_frame(p: &Path, w: u32, h: u32, shade: u8) {
    let f = std::fs::File::create(p).unwrap();
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [shade, (i % 255) as u8, 255 - shade, if i % 7 == 0 { 0 } else { 255 }]).collect();
    e.write_header().unwrap().write_image_data(&px).unwrap();
}

fn make_theme(tag: &str) -> PathBuf {
    let d = tmpdir(tag);
    for i in 0..3 { write_frame(&d.join(format!("frames/{:04}.png", i + 1)), 64, 36, i as u8 * 100); }
    std::fs::write(d.join("theme.json"), r##"{"name":"t","fps":30,"loop":false,"background":"#000000","fit":"contain",
        "progress_bar":true,"frames":["frames/0001.png","frames/0002.png","frames/0003.png"]}"##).unwrap();
    d
}

fn req(s: &Path, l: &str) -> String { ipc::request(s, l, Duration::from_secs(3)).unwrap() }

fn wait_up(s: &Path) {
    for _ in 0..200 { if ipc::request(s, "ping", Duration::from_millis(100)).is_ok() { return; } std::thread::sleep(Duration::from_millis(10)); }
    panic!("server never came up");
}

#[test]
fn socket_handoff_state_machine() {
    let d = make_theme("handoff");
    let sock = d.join("splash.sock");
    let prev = d.join("preview");
    let (dd, ss, pp) = (d.clone(), sock.clone(), prev.clone());
    let h = std::thread::spawn(move || {
        let theme = Theme::load(&dd).unwrap();
        let mut out = HeadlessOutput::new(320, 240, Some(pp), 8).unwrap();
        let cfg = server::Config { socket: ss, chime: None, quit_wait: Duration::ZERO, cache_budget: 1 << 20 };
        server::run(theme, &mut out, &cfg, None).unwrap()
    });
    wait_up(&sock);
    assert_eq!(req(&sock, "ping"), "ok running");
    assert_eq!(req(&sock, "status Mounting filesystems"), "ok");
    assert_eq!(req(&sock, "progress 40"), "ok");
    assert_eq!(req(&sock, "info"), "ok state=running progress=40 status=Mounting filesystems");
    assert!(req(&sock, "bogus").starts_with("err"));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(req(&sock, "deactivate"), "ok deactivated");
    assert_eq!(req(&sock, "deactivate"), "ok deactivated");
    assert_eq!(req(&sock, "ping"), "ok deactivated");
    assert_eq!(req(&sock, "quit"), "ok quitting");
    let sum = h.join().unwrap();
    assert!(sum.deactivated && !sum.handed_off);
    assert!(sum.frames >= 3, "frames {}", sum.frames);
    assert!(!sock.exists(), "socket removed on exit");
    assert!(prev.join("frame-0000.png").is_file());
    assert!(prev.join("handoff-last-frame.png").is_file());
    let last = ammonite_splash::theme::decode_png(&prev.join("handoff-last-frame.png")).unwrap();
    assert_eq!((last.w, last.h), (320, 240));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn refuses_second_instance_and_clears_stale_socket() {
    let d = make_theme("second");
    let sock = d.join("s.sock");
    // stale socket file (no listener)
    drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
    assert!(sock.exists());
    let (dd, ss) = (d.clone(), sock.clone());
    let h = std::thread::spawn(move || {
        let mut out = HeadlessOutput::new(64, 64, None, 0).unwrap();
        let cfg = server::Config { socket: ss, chime: None, quit_wait: Duration::ZERO, cache_budget: 0 };
        server::run(Theme::load(&dd).unwrap(), &mut out, &cfg, None).unwrap()
    });
    wait_up(&sock);
    let mut out2 = HeadlessOutput::new(64, 64, None, 0).unwrap();
    let cfg2 = server::Config { socket: sock.clone(), chime: None, quit_wait: Duration::ZERO, cache_budget: 0 };
    let e = server::run(Theme::load(&d).unwrap(), &mut out2, &cfg2, None).unwrap_err();
    assert!(e.contains("another ammonite-splash"), "{e}");
    assert_eq!(req(&sock, "quit"), "ok quitting");
    let s = h.join().unwrap();
    assert!(!s.deactivated);
    let _ = std::fs::remove_dir_all(&d);
}


/// Fake display that "unplugs" after a few frames (like simpledrm when amdgpu loads), then a new
/// card with a different size becomes available; DROP_MASTER on a dead card fails.
struct HotSwapOutput { size: (u32, u32), frames: u32, lose_after: u32, lost: bool, reopen_tries: u32, swapped: bool, buf: Vec<u32>, log: std::sync::Arc<std::sync::Mutex<Vec<String>>> }

impl output::Output for HotSwapOutput {
    fn name(&self) -> &'static str { "fake" }
    fn size(&self) -> (u32, u32) { self.size }
    fn render(&mut self, draw: &mut dyn FnMut(&mut output::Canvas, bool)) -> Result<(), String> {
        if self.lost { return Err("SETCRTC: No such device (os error 19)".into()); }
        if !self.swapped && self.frames == self.lose_after { self.lost = true; return Err("SETCRTC: No such device (os error 19)".into()); }
        self.buf.resize((self.size.0 * self.size.1) as usize, 0);
        let (w, h) = self.size;
        draw(&mut output::Canvas { w, h, stride: w as usize, pixels: &mut self.buf }, self.frames == 0);
        self.frames += 1;
        self.log.lock().unwrap().push(format!("frame {w}x{h}"));
        Ok(())
    }
    fn deactivate(&mut self) -> Result<(), String> { if self.lost { Err("DROP_MASTER: No such device".into()) } else { Ok(()) } }
    fn can_detect_handoff(&self) -> bool { true }
    fn handed_off(&mut self) -> bool { false }
    fn lost(&self) -> bool { self.lost }
    fn reopen(&mut self) -> Result<bool, String> {
        self.reopen_tries += 1;
        if self.reopen_tries < 3 { return Err("no other /dev/dri/card* yet".into()); }
        self.lost = false; self.swapped = true; self.size = (200, 100);
        self.log.lock().unwrap().push("reopened".into());
        Ok(true)
    }
}

fn run_fake(tag: &str, mut out: HotSwapOutput, quit_wait: Duration, actions: &[(&str, &str, u64)]) -> (server::Summary, Duration) {
    let d = make_theme(tag);
    let sock = d.join("s.sock");
    let (dd, ss) = (d.clone(), sock.clone());
    let h = std::thread::spawn(move || {
        let cfg = server::Config { socket: ss, chime: None, quit_wait, cache_budget: 1 << 20 };
        server::run(Theme::load(&dd).unwrap(), &mut out, &cfg, None).unwrap()
    });
    wait_up(&sock);
    let mut t_quit = std::time::Instant::now();
    for (cmd, want, sleep_ms) in actions {
        std::thread::sleep(Duration::from_millis(*sleep_ms));
        if *cmd == "quit" { t_quit = std::time::Instant::now(); }
        assert_eq!(req(&sock, cmd), *want);
    }
    let s = h.join().unwrap();
    let _ = std::fs::remove_dir_all(&d);
    (s, t_quit.elapsed())
}

fn fake(lose_after: u32) -> (HotSwapOutput, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    (HotSwapOutput { size: (320, 180), frames: 0, lose_after, lost: false, reopen_tries: 0, swapped: false, buf: Vec::new(), log: log.clone() }, log)
}

#[test]
fn enodev_hot_swap_resumes_on_new_card() {
    let (out, log) = fake(1);
    let (s, _) = run_fake("hotswap", out, Duration::from_millis(200), &[("ping", "ok running", 400), ("deactivate", "ok deactivated", 0), ("quit", "ok quitting", 50)]);
    let log = log.lock().unwrap().clone();
    let at = log.iter().position(|l| l == "reopened").expect("reopened on the new card");
    assert_eq!(log[0], "frame 320x180");
    assert!(log[at + 1..].iter().any(|l| l == "frame 200x100"), "rendering resumed at the new card's size: {log:?}");
    assert_eq!(s.reopened, 1);
    assert!(s.deactivated && !s.lost);
}

#[test]
fn dead_display_at_quit_skips_handoff_wait() {
    // Card dies and no replacement appears before deactivate/quit (reopen keeps failing early on).
    let (mut out, _) = fake(1);
    out.reopen_tries = u32::MIN;
    let (s, quit_took) = run_fake("deadquit", out, Duration::from_secs(5), &[("deactivate", "ok deactivated", 60), ("quit", "ok quitting", 0)]);
    assert!(s.deactivated && s.lost && !s.handed_off);
    assert!(quit_took < Duration::from_secs(2), "quit waited {quit_took:?} on a dead display");
}


/// Fake display for 0.1.3: health poll marks it lost while the last frame is held (simpledrm
/// unplugged after the animation finished), and the compositor "paints" some time after quit.
struct HeldOutput { size: (u32, u32), lost: bool, polls: u32, swapped: bool, buf: Vec<u32>, frames: Vec<(u32, u32)>,
    paint_at: Option<std::time::Instant>, handoff_after: Duration, deactivated: bool }

impl output::Output for HeldOutput {
    fn name(&self) -> &'static str { "fake-held" }
    fn size(&self) -> (u32, u32) { self.size }
    fn render(&mut self, draw: &mut dyn FnMut(&mut output::Canvas, bool)) -> Result<(), String> {
        if self.lost { return Err("device lost".into()); }
        self.buf.resize((self.size.0 * self.size.1) as usize, 0);
        let (w, h) = self.size;
        draw(&mut output::Canvas { w, h, stride: w as usize, pixels: &mut self.buf }, true);
        self.frames.push(self.size);
        Ok(())
    }
    fn deactivate(&mut self) -> Result<(), String> { self.deactivated = true; self.paint_at = Some(std::time::Instant::now() + self.handoff_after); Ok(()) }
    fn can_detect_handoff(&self) -> bool { true }
    fn handed_off(&mut self) -> bool { self.paint_at.map_or(false, |t| std::time::Instant::now() >= t) }
    fn poll(&mut self) {
        self.polls += 1;
        // 3-frame theme at 30 fps is held after 0.1 s; unplug on the 3rd poll (~0.75 s).
        if !self.swapped && self.polls == 3 { self.lost = true; }
    }
    fn lost(&self) -> bool { self.lost }
    fn reopen(&mut self) -> Result<bool, String> { self.lost = false; self.swapped = true; self.size = (160, 90); Ok(true) }
    fn vsync(&self) -> bool { self.swapped }
}

#[test]
fn held_last_frame_still_hot_swaps_and_quit_waits_for_compositor() {
    let d = make_theme("held");
    let sock = d.join("s.sock");
    let (dd, ss) = (d.clone(), sock.clone());
    let h = std::thread::spawn(move || {
        let mut out = HeldOutput { size: (320, 180), lost: false, polls: 0, swapped: false, buf: Vec::new(), frames: Vec::new(),
            paint_at: None, handoff_after: Duration::from_millis(700), deactivated: false };
        let cfg = server::Config { socket: ss, chime: None, quit_wait: Duration::from_secs(10), cache_budget: 1 << 20 };
        let s = server::run(Theme::load(&dd).unwrap(), &mut out, &cfg, None).unwrap();
        (s, out.frames)
    });
    wait_up(&sock);
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(req(&sock, "deactivate"), "ok deactivated");
    let t = std::time::Instant::now();
    assert_eq!(req(&sock, "quit"), "ok quitting");
    let (s, frames) = h.join().unwrap();
    let took = t.elapsed();
    assert_eq!(s.reopened, 1, "swapped cards while holding the last frame");
    assert_eq!(*frames.last().unwrap(), (160, 90), "held frame redrawn on the new card: {frames:?}");
    assert!(s.handed_off, "waited for the compositor's frame");
    assert!(took >= Duration::from_millis(600) && took < Duration::from_secs(3), "quit wait {took:?}");
    let _ = std::fs::remove_dir_all(&d);
}
