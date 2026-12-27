//! Wait music through every hardware PipeWire sink. The ALSA chime plays on all outputs;
//! continuing on only the default sink can send the music to a silent monitor, and before
//! WirePlumber enumerates the cards the default is auto_null.
use crate::chime::{self, Pcm};
use crate::log;
use crate::wav::Wav;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PwSink {
    pub name: String,
    pub serial: String,
    pub card: Option<u32>,
    pub dev: Option<u32>,
}

fn number(v: Option<&serde_json::Value>) -> Option<u32> {
    let v = v?;
    v.as_u64().and_then(|n| u32::try_from(n).ok()).or_else(|| v.as_str()?.parse().ok())
}

pub fn parse_sinks(json: &[u8]) -> Vec<PwSink> {
    let Ok(serde_json::Value::Array(objects)) = serde_json::from_slice::<serde_json::Value>(json) else { return Vec::new() };
    let mut out: Vec<PwSink> = Vec::new();
    for o in objects {
        let p = &o["info"]["props"];
        if p["media.class"].as_str() != Some("Audio/Sink") { continue; }
        let Some(name) = p["node.name"].as_str() else { continue };
        if name.is_empty() || name == "auto_null" || name.starts_with("auto_null.") { continue; }
        let serial = number(p.get("object.serial")).map(|n| n.to_string()).unwrap_or_else(|| name.to_string());
        if out.iter().any(|s| s.name == name) { continue; }
        out.push(PwSink { name: name.to_string(), serial, card: number(p.get("alsa.card")), dev: number(p.get("alsa.device")) });
    }
    out
}

/// Match the outputs used by the ALSA chime. Virtual sinks and auto_null are never chosen.
pub fn select_sinks(sinks: &[PwSink], pcms: &[Pcm], device: Option<&str>) -> Vec<PwSink> {
    let wanted = match device {
        Some(d) => vec![d.to_string()],
        None => chime::select_all(pcms),
    };
    sinks.iter().filter(|s| {
        let (Some(c), Some(d)) = (s.card, s.dev) else { return false };
        wanted.iter().any(|w| w == &format!("plughw:{c},{d}") || w == &format!("hw:{c},{d}"))
    }).cloned().collect()
}

fn user_command(uid: u32, gid: u32, program: &str) -> Command {
    // SAFETY: geteuid has no preconditions.
    let mut c = if unsafe { libc::geteuid() } == 0 && uid != 0 {
        let mut c = Command::new("/usr/bin/setpriv");
        c.arg(format!("--reuid={uid}")).arg(format!("--regid={gid}")).arg("--clear-groups")
         .arg("--").arg(program);
        c
    } else {
        Command::new(program)
    };
    let runtime = format!("/run/user/{uid}");
    c.env("XDG_RUNTIME_DIR", &runtime)
     .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={runtime}/bus"))
     .env_remove("PIPEWIRE_CONFIG_DIR")
     .env_remove("PIPEWIRE_REMOTE")
     .current_dir("/");
    c
}

fn done() -> bool {
    chime::STOP_WAIT.load(Ordering::SeqCst) || chime::CANCEL.load(Ordering::SeqCst)
}

fn discover(uid: u32, gid: u32) -> Vec<PwSink> {
    let mut c = user_command(uid, gid, "/usr/bin/pw-dump");
    c.arg("Node").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(mut child) = c.spawn() else { return Vec::new() };
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut data = Vec::new();
        let _ = stdout.read_to_end(&mut data);
        data
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(1) && !done() => std::thread::sleep(Duration::from_millis(10)),
            _ => { let _ = child.kill(); let _ = child.wait(); break; }
        }
    }
    let data = reader.join().unwrap_or_default();
    parse_sinks(&data)
}

/// Fade in the continuation so the first samples are not a click.
pub fn faded_sample(sample: i16, frame: usize, rate: u32) -> i16 {
    let fade = (rate as usize / 5).max(1);
    if frame >= fade { sample } else { (sample as i32 * frame as i32 / fade as i32) as i16 }
}

struct Player {
    sink: PwSink,
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    written: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}
impl Drop for Player {
    fn drop(&mut self) { self.stop(); }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_player(uid: u32, gid: u32, sink: PwSink, w: Arc<Wav>, position: usize) -> Option<Player> {
    let mut c = user_command(uid, gid, "/usr/bin/pw-play");
    c.args([
        "--raw".to_string(), "--format".into(), "s16".into(),
        "--rate".into(), w.rate.to_string(), "--channels".into(), w.channels.to_string(),
        "--latency".into(), "100ms".into(), "--volume".into(), "1.0".into(),
        "--target".into(), sink.serial.clone(),
        "--properties".into(),
        "{ application.name = \"Ammonite Boot Splash\" node.dont-reconnect = true node.dont-fallback = true state.restore-props = false state.restore-target = false }".into(),
        "-".into(),
    ])
    .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::inherit());
    // SAFETY: only async-signal-safe prctl is called between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => { log!("chime: could not start PipeWire playback on {}: {e}", sink.name); return None; }
    };
    let input = child.stdin.take().unwrap();
    let fd = input.as_raw_fd();
    // SAFETY: fd belongs to input and remains open.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK); }
        libc::fcntl(fd, libc::F_SETPIPE_SZ, 4096);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicU64::new(0));
    let (s, f, n) = (stop.clone(), finished.clone(), written.clone());
    let name = sink.name.clone();
    let thread = std::thread::spawn(move || {
        let mut guard = ChildGuard(child);
        write_loop(&mut guard.0, input, &w, position, &s, &n, &name);
        f.store(true, Ordering::SeqCst);
    });
    log!("chime: continuing wait music through PipeWire for uid {uid} on {}", sink.name);
    Some(Player { sink, stop, finished, written, thread: Some(thread) })
}

fn write_loop(child: &mut Child, input: ChildStdin, w: &Wav, position: usize, stop: &AtomicBool, written: &AtomicU64, name: &str) {
    let fd = input.as_raw_fd();
    let ch = w.channels as usize;
    let frames = w.samples.len() / ch;
    let mut pos = position % frames;
    let mut count = 0usize;
    while !stop.load(Ordering::SeqCst) && !done() {
        if matches!(child.try_wait(), Ok(Some(_))) {
            log!("chime: PipeWire player on {name} exited");
            break;
        }
        let n = (frames - pos).min(1024);
        let mut bytes = Vec::with_capacity(n * ch * 2);
        for i in 0..n {
            for c in 0..ch {
                bytes.extend_from_slice(&faded_sample(w.samples[(pos + i) * ch + c], count + i, w.rate).to_le_bytes());
            }
        }
        let mut off = 0;
        let mut failed = false;
        while off < bytes.len() && !stop.load(Ordering::SeqCst) && !done() {
            let end = (off + 2048).min(bytes.len());
            // SAFETY: bytes[off..end] is valid for the duration of write.
            let rc = unsafe { libc::write(fd, bytes[off..].as_ptr() as *const libc::c_void, end - off) };
            if rc > 0 {
                off += rc as usize;
            } else {
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if rc < 0 && (err == libc::EAGAIN || err == libc::EINTR) {
                    if matches!(child.try_wait(), Ok(Some(_))) { failed = true; break; }
                    std::thread::sleep(Duration::from_millis(10));
                } else {
                    failed = true;
                    break;
                }
            }
        }
        if failed || off < bytes.len() { break; }
        pos = (pos + n) % frames;
        count += n;
        written.store(count as u64, Ordering::SeqCst);
    }
    drop(input);
}

pub fn play(w: &Wav, position: u64, uid: u32, gid: u32, device: Option<&str>) {
    if w.samples.is_empty() || w.channels == 0 { return; }
    let w = Arc::new(w.clone());
    let started = Instant::now();
    let mut music_start: Option<Instant> = None;
    let mut players: Vec<Player> = Vec::new();
    let mut attempts: std::collections::HashMap<String, (u32, Instant)> = std::collections::HashMap::new();
    let mut retired: Vec<(String, u64)> = Vec::new();
    let mut announced_wait = false;

    while !done() {
        let sinks = discover(uid, gid);
        if done() { break; }
        let pcms = chime::read_pcms();
        let mut selected = select_sinks(&sinks, &pcms, device);
        // Bluetooth or another non-ALSA output: use it only when no hardware ALSA sink appeared.
        if selected.is_empty() && started.elapsed() >= Duration::from_secs(10) {
            selected = sinks.iter().filter(|s| s.name.starts_with("bluez_output.")).cloned().collect();
            if selected.is_empty() {
                if let Some(s) = sinks.iter().find(|s| s.card.is_some()) { selected.push(s.clone()); }
            }
        }
        let mut i = 0;
        while i < players.len() {
            let p = &players[i];
            let keep = selected.iter().any(|s| s.name == p.sink.name && s.serial == p.sink.serial);
            if !keep || p.finished.load(Ordering::SeqCst) {
                let mut p = players.remove(i);
                p.stop();
                retired.push((p.sink.name.clone(), p.written.load(Ordering::SeqCst)));
            } else {
                i += 1;
            }
        }
        for sink in selected {
            if done() { break; }
            if players.iter().any(|p| p.sink.name == sink.name) { continue; }
            if let Some((count, last)) = attempts.get(&sink.name) {
                if *count >= 3 || last.elapsed() < Duration::from_secs(1) { continue; }
            }
            let ms = *music_start.get_or_insert_with(Instant::now);
            let pos = position as usize + (ms.elapsed().as_secs_f64() * w.rate as f64) as usize;
            let e = attempts.entry(sink.name.clone()).or_insert((0, Instant::now()));
            e.0 += 1;
            e.1 = Instant::now();
            if let Some(p) = start_player(uid, gid, sink, w.clone(), pos) { players.push(p); }
        }
        if players.is_empty() && !announced_wait {
            log!("chime: waiting for PipeWire hardware sinks before continuing wait music");
            announced_wait = true;
        }
        let next = Instant::now() + Duration::from_millis(700);
        while Instant::now() < next && !done() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    for mut p in players.drain(..) {
        p.stop();
        retired.push((p.sink.name.clone(), p.written.load(Ordering::SeqCst)));
    }
    let max = retired.iter().map(|r| r.1).max().unwrap_or(0);
    let details = retired.iter().map(|(n, c)| format!("{n}={:.1} s", *c as f64 / w.rate.max(1) as f64)).collect::<Vec<_>>().join(", ");
    log!("chime: PipeWire wait music ended after {:.1} s ({:.1} s queued; {})",
         started.elapsed().as_secs_f64(), max as f64 / w.rate.max(1) as f64,
         if details.is_empty() { "no PipeWire hardware sink played".to_string() } else { details });
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = r#"[
      {"info":{"props":{"media.class":"Audio/Sink","node.name":"auto_null","object.serial":40}}},
      {"info":{"props":{"media.class":"Audio/Sink","node.name":"alsa_output.hdmi","object.serial":69,"alsa.card":1,"alsa.device":3}}},
      {"info":{"props":{"media.class":"Audio/Sink","node.name":"alsa_output.analog","object.serial":71,"alsa.card":"0","alsa.device":"0"}}},
      {"info":{"props":{"media.class":"Audio/Sink","node.name":"alsa_output.usb","object.serial":73,"alsa.card":3,"alsa.device":0}}},
      {"info":{"props":{"media.class":"Audio/Sink","node.name":"alsa_output.hdmi-unplugged","object.serial":75,"alsa.card":2,"alsa.device":3}}},
      {"info":{"props":{"media.class":"Audio/Source","node.name":"alsa_input.usb","object.serial":76,"alsa.card":3,"alsa.device":0}}},
      {"info":{"props":{"media.class":"Audio/Sink","node.name":"virtual","object.serial":77}}},
      {"id":1}
    ]"#;

    fn pcms() -> Vec<Pcm> {
        vec![
            Pcm { card: 0, dev: 0, hdmi: false, connected: None },
            Pcm { card: 1, dev: 3, hdmi: true, connected: Some(true) },
            Pcm { card: 2, dev: 3, hdmi: true, connected: Some(false) },
            Pcm { card: 3, dev: 0, hdmi: false, connected: None },
        ]
    }

    #[test]
    fn dummy_sink_is_not_ready() {
        let d = br#"[{"info":{"props":{"media.class":"Audio/Sink","node.name":"auto_null","object.serial":40}}}]"#;
        assert!(parse_sinks(d).is_empty());
        assert!(parse_sinks(b"not json").is_empty());
    }

    #[test]
    fn wait_music_targets_every_chime_output() {
        let s = select_sinks(&parse_sinks(DUMP.as_bytes()), &pcms(), None);
        let names: Vec<_> = s.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alsa_output.hdmi", "alsa_output.analog", "alsa_output.usb"]);
        assert_eq!(s[2].serial, "73");
    }

    #[test]
    fn late_sinks_join_and_explicit_device_is_respected() {
        let all = parse_sinks(DUMP.as_bytes());
        let early = select_sinks(&all[..1], &pcms(), None);
        assert_eq!(early.len(), 1);
        assert_eq!(select_sinks(&all, &pcms(), None).len(), 3);
        let one = select_sinks(&all, &pcms(), Some("plughw:3,0"));
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].name, "alsa_output.usb");
    }

    #[test]
    fn continuation_fades_in() {
        assert_eq!(faded_sample(1000, 0, 48000), 0);
        assert_eq!(faded_sample(1000, 4800, 48000), 500);
        assert_eq!(faded_sample(-1000, 9600, 48000), -1000);
    }
}
