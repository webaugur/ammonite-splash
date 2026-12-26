//! Startup chime: wait for an ALSA playback PCM, play the WAV through a dlopen()ed
//! libasound.so.2 (falls back to aplay), then close the PCM right away so PipeWire gets it.
use crate::log;
use crate::wav::Wav;
use crate::mixer::{AlsaMixer, TempUnmuteGuard};
use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set when the splash exits on SIGTERM/SIGINT: stop waiting for a card and cut the chime short
/// so the mixer switches we unmuted get restored before the process ends.
pub static CANCEL: AtomicBool = AtomicBool::new(false);
pub fn cancel() { CANCEL.store(true, Ordering::SeqCst); }
use std::time::{Duration, Instant};

/// Set by the server when the splash is done waiting for the desktop (compositor painted, exiting,
/// timeout): ends the optional wait-music loop promptly. The gong itself is never cut by this.
pub static STOP_WAIT: AtomicBool = AtomicBool::new(false);
pub fn stop_wait() { STOP_WAIT.store(true, Ordering::SeqCst); }
/// Set when the wait loop ended because PipeWire/WirePlumber came up (so they can open the card).
pub static PIPEWIRE_UP: AtomicBool = AtomicBool::new(false);

/// The wait music starts this long before the gong file ends (the gong has decayed to about -35 dB by
/// then: its RMS is -10 dB at the strike, -28 dB at 4 s, -36 dB at 5 s, -44 dB at 6 s) ...
pub const WAIT_OVERLAP: Duration = Duration::from_millis(3500);
/// ... and fades in over this long (sin^2 curve), so there is no gap and no bump between them.
pub const WAIT_FADE: Duration = Duration::from_millis(2000);

/// Where the wait music joins the gong, in frames: it starts overlap_frames before the end of the
/// gong and reaches full level fade_frames after that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crossfade { pub overlap_frames: usize, pub fade_frames: usize }
impl Crossfade {
    pub fn for_rate(rate: u32) -> Crossfade {
        Crossfade { overlap_frames: (WAIT_OVERLAP.as_secs_f64() * rate as f64) as usize, fade_frames: (WAIT_FADE.as_secs_f64() * rate as f64) as usize }
    }
    /// Fade-in gain for the i-th frame after the wait music starts: 0 -> 1 along sin^2.
    pub fn gain(&self, i: usize) -> f32 {
        if i >= self.fade_frames { 1.0 } else { let x = (i as f32 / self.fade_frames as f32) * std::f32::consts::FRAC_PI_2; x.sin().powi(2) }
    }
}

/// gong[start..] with the wait loop (from its first frame) mixed in under the fade-in; saturating add.
pub fn mix_tail(gong: &[i16], wait: &[i16], ch: usize, start_frame: usize, xf: &Crossfade) -> Vec<i16> {
    let wf = wait.len() / ch;
    let gf = gong.len() / ch;
    let mut out = Vec::with_capacity((gf - start_frame) * ch);
    for i in 0..gf - start_frame {
        let g = xf.gain(i);
        for c in 0..ch {
            let v = gong[(start_frame + i) * ch + c] as i32 + (wait[(i % wf) * ch + c] as f32 * g).round() as i32;
            out.push(v.clamp(-32768, 32767) as i16);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct ChimeOpts {
    pub path: PathBuf,
    pub device: Option<String>,
    pub wait: Duration,
    /// Seamless loop played after the gong while the desktop is still coming up (None: silence).
    pub wait_chime: Option<PathBuf>,
    /// End the loop as soon as a PipeWire socket appears, so WirePlumber can open the cards
    /// (we hold them exclusively through hw: PCMs). Default true.
    pub wait_stop_on_pipewire: bool,
}

/// Is a PipeWire server socket present (a user session started its audio stack)?
pub fn pipewire_up() -> bool {
    std::fs::read_dir("/run/user").map(|d| d.flatten().any(|e| e.path().join("pipewire-0").exists())).unwrap_or(false)
}

/// Has alsa-restore.service finished since boot? (Only meaningful once the real root runs.)
pub fn alsa_restore_done() -> bool {
    std::process::Command::new("systemctl").args(["is-active", "alsa-restore.service"]).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active").unwrap_or(false)
}

/// Where the streaming code writes samples: the real ALSA PCM, or a fake in tests.
pub trait Sink {
    /// Write up to n frames from the start of buf; Ok(frames written) or Err(errno).
    fn write(&mut self, buf: &[i16], frames: usize) -> Result<usize, i32>;
    /// Try to recover from an error (xrun, suspend); false if the device is unusable.
    fn recover(&mut self, errno: i32) -> bool;
    /// Play out what is queued, then stop.
    fn drain(&mut self);
    /// Stop at once, discarding what is queued.
    fn drop_now(&mut self);
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StreamStats { pub xruns: u32, pub ok: bool, pub waited: bool, pub wait_frames: u64 }

/// Write all of buf (frames of ch samples) in chunks. Ok(true) when done, Ok(false) when
/// abort() went true first, Err(()) when the device died.
fn push(sink: &mut dyn Sink, buf: &[i16], ch: usize, chunk: usize, st: &mut StreamStats, abort: &dyn Fn() -> bool) -> Result<bool, ()> {
    let total = buf.len() / ch;
    let mut off = 0;
    while off < total {
        if abort() { return Ok(false); }
        let n = (total - off).min(chunk);
        match sink.write(&buf[off * ch..], n) {
            Ok(w) => off += w,
            Err(e) => {
                if e == libc::EPIPE || e == libc::ESTRPIPE { st.xruns += 1; }
                if !sink.recover(e) { return Err(()); }
            }
        }
    }
    Ok(true)
}

/// Gong, with the wait music (optional) fading in under its decaying tail, then the wait loop until
/// stop() says so. Before the crossfade starts the gong is only cut by cancel(); stop() set by then means
/// no wait music at all (plain gong, drained). From the crossfade on, cancel() or stop() ends playback with
/// an immediate drop, so nothing keeps playing (or holding the card) after the splash is done. The whole
/// thing is one continuous stream: no silence, no drain, no re-prepare between gong and music.
pub fn stream(sink: &mut dyn Sink, gong: &[i16], wait: Option<&[i16]>, ch: usize, xf: Crossfade, chunk: usize,
              cancel: &dyn Fn() -> bool, stop: &dyn Fn() -> bool) -> StreamStats {
    let mut st = StreamStats::default();
    let gf = gong.len() / ch;
    let wait = wait.filter(|w| w.len() >= ch && gf > 0);
    let Some(wait) = wait else {
        match push(sink, gong, ch, chunk, &mut st, cancel) { Ok(_) => {}, Err(()) => return st }
        sink.drain(); st.ok = true; return st
    };
    let start = gf.saturating_sub(xf.overlap_frames);
    match push(sink, &gong[..start * ch], ch, chunk, &mut st, cancel) { Ok(_) => {}, Err(()) => return st }
    if cancel() || stop() {
        // Not worth starting the music now: finish the gong as it is.
        match push(sink, &gong[start * ch..], ch, chunk, &mut st, cancel) { Ok(_) => {}, Err(()) => return st }
        sink.drain(); st.ok = true; return st
    }
    st.waited = true;
    let abort = || cancel() || stop();
    let mixed = mix_tail(gong, wait, ch, start, &xf);
    match push(sink, &mixed, ch, chunk, &mut st, &abort) { Ok(true) => {}, Ok(false) => { sink.drop_now(); st.ok = true; return st }, Err(()) => return st }
    let frames = wait.len() / ch;
    let mut pos = (gf - start) % frames;
    st.wait_frames = (gf - start) as u64;
    loop {
        if abort() { sink.drop_now(); st.ok = true; return st }
        let n = (frames - pos).min(chunk);
        match sink.write(&wait[pos * ch..], n) {
            Ok(w) => { pos = (pos + w) % frames; st.wait_frames += w as u64; }
            Err(e) => {
                if e == libc::EPIPE || e == libc::ESTRPIPE { st.xruns += 1; }
                if !sink.recover(e) { return st }
            }
        }
    }
}

/// The ALSA PCM as a Sink.
struct AlsaSink { pcm: *mut c_void, writei: Writei, recover: Recover, drain: PcmFn, drop: PcmFn, ch: usize }
impl Sink for AlsaSink {
    fn write(&mut self, buf: &[i16], frames: usize) -> Result<usize, i32> {
        debug_assert!(buf.len() >= frames * self.ch);
        // SAFETY: pcm is an open PCM; buf holds at least frames*ch samples.
        let r = unsafe { (self.writei)(self.pcm, buf.as_ptr() as *const c_void, frames as c_ulong) };
        if r < 0 { Err(-(r as i32)) } else { Ok(r as usize) }
    }
    fn recover(&mut self, errno: i32) -> bool { unsafe { (self.recover)(self.pcm, -errno, 1) >= 0 } }
    fn drain(&mut self) { unsafe { (self.drain)(self.pcm); } }
    fn drop_now(&mut self) { unsafe { (self.drop)(self.pcm); } }
}

/// Parse a /dev/snd node name "pcmC<card>D<device>p" (playback only).
pub fn parse_playback_pcm(name: &str) -> Option<(u32, u32)> {
    let rest = name.strip_prefix("pcmC")?.strip_suffix('p')?;
    let (c, d) = rest.split_once('D')?;
    Some((c.parse().ok()?, d.parse().ok()?))
}

/// ALSA devices to try, best first: analog/USB cards before HDMI/DisplayPort ones, then by
/// card and device number; "default" last (at boot it often points at PipeWire, which is not
/// running yet and fails with "Host is down").
pub fn order_devices(pcms: &[(u32, u32, bool)]) -> Vec<String> {
    let mut v = pcms.to_vec();
    v.sort_by_key(|&(c, d, hdmi)| (hdmi, c, d));
    v.dedup();
    let mut out: Vec<String> = v.iter().map(|&(c, d, _)| format!("plughw:{c},{d}")).collect();
    out.push("default".into());
    out
}

fn card_is_hdmi(card: u32) -> bool {
    let id = std::fs::read_to_string(format!("/proc/asound/card{card}/id")).unwrap_or_default().to_ascii_uppercase();
    id.contains("HDMI") || id.contains("NVIDIA") || id.contains("DISPLAYPORT")
}

/// Playback PCMs currently in /dev/snd as (card, device, is_hdmi).
pub fn playback_pcms() -> Vec<(u32, u32, bool)> {
    std::fs::read_dir("/dev/snd").map(|d| d.flatten().filter_map(|e| parse_playback_pcm(&e.file_name().to_string_lossy()))
        .map(|(c, d)| (c, d, card_is_hdmi(c) || d >= 3)).collect()).unwrap_or_default()
}

pub fn playback_pcm_present() -> bool { !playback_pcms().is_empty() }

/// One playback PCM with what we know about its output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pcm { pub card: u32, pub dev: u32, pub hdmi: bool, /// HDMI: monitor present (ELD); analog/USB: None
    pub connected: Option<bool> }

/// HDMI sub-device index from its /proc/asound pcm info ("id: HDMI 2"), or from the device
/// number (3 = HDMI 0, 7.. = HDMI 1..).
pub fn hdmi_index(info_id: &str, dev: u32) -> u32 {
    if let Some(n) = info_id.trim().strip_prefix("HDMI ").and_then(|s| s.trim().parse().ok()) { return n; }
    if dev == 3 { 0 } else if dev >= 7 { dev - 6 } else { 0 }
}

fn read_pcms() -> Vec<Pcm> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/dev/snd").into_iter().flatten().flatten() {
        let Some((card, dev)) = parse_playback_pcm(&e.file_name().to_string_lossy()) else { continue };
        let hdmi = card_is_hdmi(card) || dev >= 3;
        let connected = if !hdmi { None } else {
            let info = std::fs::read_to_string(format!("/proc/asound/card{card}/pcm{dev}p/info")).unwrap_or_default();
            let id = info.lines().find_map(|l| l.strip_prefix("id:")).unwrap_or("");
            let n = hdmi_index(id, dev);
            std::fs::read_to_string(format!("/proc/asound/card{card}/eld#{}.{n}", dev / 64)).ok()
                .and_then(|s| s.lines().find_map(|l| l.strip_prefix("monitor_present")).map(|v| v.trim() == "1"))
        };
        out.push(Pcm { card, dev, hdmi, connected });
    }
    out.sort_by_key(|p| (p.hdmi, p.card, p.dev));
    out
}

/// Devices to play the chime on at the same time: every analog/USB playback PCM, plus HDMI
/// outputs that report a monitor. On HDMI cards where no output reports a monitor (ELD not
/// available yet), the card's first HDMI PCM only.
pub fn select_all(pcms: &[Pcm]) -> Vec<String> {
    let mut out = Vec::new();
    for p in pcms.iter().filter(|p| !p.hdmi) { out.push(format!("plughw:{},{}", p.card, p.dev)); }
    let mut cards: Vec<u32> = pcms.iter().filter(|p| p.hdmi).map(|p| p.card).collect();
    cards.sort();
    cards.dedup();
    for c in cards {
        let h: Vec<&Pcm> = pcms.iter().filter(|p| p.hdmi && p.card == c).collect();
        let live: Vec<&&Pcm> = h.iter().filter(|p| p.connected == Some(true)).collect();
        if !live.is_empty() {
            for p in live { out.push(format!("plughw:{},{}", p.card, p.dev)); }
        } else if h.iter().all(|p| p.connected.is_none()) {
            if let Some(p) = h.iter().min_by_key(|p| p.dev) { out.push(format!("plughw:{},{}", p.card, p.dev)); }
        }
    }
    out
}

pub fn spawn(opts: ChimeOpts) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let wav = match crate::wav::load(&opts.path) { Ok(w) => w, Err(e) => { log!("chime: {e}"); return; } };
        let wait_wav: Option<Wav> = opts.wait_chime.as_ref().and_then(|p| match crate::wav::load(p) {
            Ok(w) if w.rate == wav.rate && w.channels == wav.channels && w.frames() > 0 => Some(w),
            Ok(w) => { log!("chime: wait loop {} is {} ch @ {} Hz but the gong is {} ch @ {} Hz; skipping the wait loop", p.display(), w.channels, w.rate, wav.channels, wav.rate); None }
            Err(e) => { log!("chime: wait loop: {e}"); None }
        });
        let t0 = Instant::now();
        // Wait for the first playback PCM, then a short settle window so cards that probe a
        // little slower (e.g. HDA PCH right after USB audio) are there too.
        while playback_pcms().is_empty() && opts.device.is_none() {
            if CANCEL.load(Ordering::SeqCst) { return; }
            if t0.elapsed() >= opts.wait { log!("chime: no playback PCM in /dev/snd after {:?}; skipping", opts.wait); return; }
            std::thread::sleep(Duration::from_millis(100));
        }
        // #15: ammonite-initramfs loads the audio drivers before the splash. Count the time already
        // elapsed since then, so the chime starts with the first frames instead of always waiting 1.5 s.
        let settle_end = Instant::now() + remaining_settle();
        while Instant::now() < settle_end && t0.elapsed() < opts.wait && !CANCEL.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
        // Open every chosen device (sequentially: libasound config loading is not thread-safe),
        // unmute each card, then write the WAV to all of them in parallel.
        let mut first_err = false;
        loop {
            if CANCEL.load(Ordering::SeqCst) { return; }
            let devs: Vec<String> = match &opts.device { Some(d) => vec![d.clone()], None => select_all(&read_pcms()) };
            if !devs.is_empty() {
                match play_all(&wav, wait_wav.as_ref(), opts.wait_stop_on_pipewire, &devs) {
                    Ok(played) => {
                        log!("chime: played {} ({:.1}s) on {} after {:.1} s", opts.path.display(), wav.duration_secs(), played.join(", "), t0.elapsed().as_secs_f64());
                        if PIPEWIRE_UP.load(Ordering::SeqCst) && !STOP_WAIT.load(Ordering::SeqCst) && !CANCEL.load(Ordering::SeqCst) {
                            if let Some(w) = wait_wav.as_ref() {
                                continue_through_pipewire(w, WAIT_POSITION.load(Ordering::SeqCst));
                            }
                        }
                        return;
                    }
                    Err(e) => { if !first_err { log!("chime: {e}; retrying while sound cards finish probing"); } first_err = true; }
                }
            }
            if t0.elapsed() >= opts.wait { break; }
            std::thread::sleep(Duration::from_millis(500));
        }
        let devs = match &opts.device { Some(d) => vec![d.clone()], None => select_all(&read_pcms()) };
        if !first_err {
            log!("chime: no usable playback device within {:?}; skipping", opts.wait);
        } else {
            log!("chime: libasound could not open {} within {:?}; trying aplay", devs.join(" "), opts.wait);
            let mut c = std::process::Command::new("aplay");
            c.arg("-q");
            if let Some(d) = devs.first() { c.arg("-D").arg(d); }
            if let Err(e) = c.arg(&opts.path).status() { log!("chime: aplay: {e}"); }
        }
    })
}

/// Requested ALSA buffer latency (microseconds), tried in order.
pub const LATENCIES_US: [c_uint; 4] = [500_000, 250_000, 200_000, 100_000];
/// Frames per snd_pcm_writei call (2048 frames = ~43 ms at 48 kHz).
pub const WRITE_CHUNK: usize = 2048;

/// Settle window after the first playback PCM shows up.
pub const SETTLE: Duration = Duration::from_millis(1500);

fn settle_after(now: f64, preloaded: Option<f64>) -> Duration {
    match preloaded {
        Some(t) if t >= 0.0 && now >= t => SETTLE.saturating_sub(Duration::from_secs_f64(now - t)),
        _ => SETTLE,
    }
}

fn remaining_settle() -> Duration {
    let preloaded = std::fs::read_to_string("/run/ammonite-initramfs-preload.uptime").ok()
        .and_then(|s| s.trim().parse::<f64>().ok());
    let now = std::fs::read_to_string("/proc/uptime").ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()));
    match now { Some(n) => settle_after(n, preloaded), None => SETTLE }
}

type PcmOpen = unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int;
type SetParams = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
type Writei = unsafe extern "C" fn(*mut c_void, *const c_void, c_ulong) -> c_long;
type Recover = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
type PcmFn = unsafe extern "C" fn(*mut c_void) -> c_int;
const SND_PCM_STREAM_PLAYBACK: c_int = 0;
const SND_PCM_FORMAT_S16_LE: c_int = 2;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;

struct Opened { dev: String, pcm: usize, card: Option<String> }

/// Open, configure and unmute every device on this thread (libasound's config loading is not
/// thread-safe), play the WAV to all of them in parallel, then close them and restore each
/// card's mixer. Returns the devices that played.
fn play_all(w: &Wav, wait: Option<&Wav>, stop_on_pipewire: bool, devices: &[String]) -> Result<Vec<String>, String> {
    // SAFETY: loading the system ALSA library and calling its documented C API with matching signatures.
    unsafe {
        let lib = libloading::Library::new("libasound.so.2").map_err(|e| e.to_string())?;
        let open: libloading::Symbol<PcmOpen> = lib.get(b"snd_pcm_open\0").map_err(|e| e.to_string())?;
        let set: libloading::Symbol<SetParams> = lib.get(b"snd_pcm_set_params\0").map_err(|e| e.to_string())?;
        let writei: Writei = *lib.get::<Writei>(b"snd_pcm_writei\0").map_err(|e| e.to_string())?;
        let recover: Recover = *lib.get::<Recover>(b"snd_pcm_recover\0").map_err(|e| e.to_string())?;
        let drain: PcmFn = *lib.get::<PcmFn>(b"snd_pcm_drain\0").map_err(|e| e.to_string())?;
        let drop_fn: PcmFn = *lib.get::<PcmFn>(b"snd_pcm_drop\0").map_err(|e| e.to_string())?;
        let close: libloading::Symbol<PcmFn> = lib.get(b"snd_pcm_close\0").map_err(|e| e.to_string())?;
        let mut opened: Vec<Opened> = Vec::new();
        let mut failed: Vec<String> = Vec::new();
        for d in devices {
            let Ok(name) = CString::new(d.as_str()) else { continue };
            let mut pcm: *mut c_void = std::ptr::null_mut();
            let r = open(&mut pcm, name.as_ptr(), SND_PCM_STREAM_PLAYBACK, 0);
            if r < 0 || pcm.is_null() { failed.push(format!("{d} (open {r})")); continue; }
            // 500 ms buffer so initrd I/O/CPU spikes cannot drain it; some drivers cap the buffer
            // time, so fall back through smaller latencies.
            let mut latency = 0;
            let mut r = -22;
            for want in LATENCIES_US {
                r = set(pcm, SND_PCM_FORMAT_S16_LE, SND_PCM_ACCESS_RW_INTERLEAVED, w.channels as c_uint, w.rate, 1, want);
                if r >= 0 { latency = want; break; }
            }
            if r < 0 { close(pcm); failed.push(format!("{d} (set_params {r})")); continue; }
            log!("chime: {d} buffer {} ms", latency / 1000);
            let card = AlsaMixer::for_pcm(&lib, pcm).map(|m| m.card.clone());
            opened.push(Opened { dev: d.clone(), pcm: pcm as usize, card });
        }
        if opened.is_empty() { return Err(format!("no device opened: {}", failed.join(", "))); }
        if !failed.is_empty() { log!("chime: skipped {}", failed.join(", ")); }
        // Temporarily unmute muted output switches, once per card; each guard restores exactly the
        // switches it unmuted when dropped (normal end, error, cancel, panic).
        let mut mixers: Vec<AlsaMixer> = Vec::new();
        let mut cards: Vec<String> = Vec::new();
        for o in &opened {
            let Some(card) = &o.card else { log!("chime: no usable mixer for {}; playing without unmute", o.dev); continue };
            if cards.contains(card) { continue; }
            cards.push(card.clone());
            if let Some(m) = AlsaMixer::open(libloading::Library::new("libasound.so.2").map_err(|e| e.to_string())?, card) { mixers.push(m); }
        }
        let guards: Vec<TempUnmuteGuard> = mixers.iter_mut().map(|m| {
            let g = TempUnmuteGuard::new(m);
            let d = g.describe();
            if !d.is_empty() { log!("chime: temporarily unmuted/raised {d}"); }
            g
        }).collect();
        let ch = w.channels as usize;
        let rate = w.rate;
        let samples: &[i16] = &w.samples;
        let wait_samples: Option<&[i16]> = wait.map(|x| x.samples.as_slice());
        PLAYING.store(true, Ordering::SeqCst);
        let t_play = Instant::now();
        let results: Vec<(String, u32, bool, bool, u64)> = std::thread::scope(|sc| {
            let hs: Vec<_> = opened.iter().map(|o| {
                let (pcm, dev) = (o.pcm, o.dev.clone());
                sc.spawn(move || {
                    // Slightly higher priority than normal if allowed (needs privileges to go below 0);
                    // otherwise stay at normal, still above the niced prefetch threads. Failure ignored.
                    // SAFETY: setpriority on the calling thread.
                    libc::setpriority(libc::PRIO_PROCESS, 0, -5);
                    let pcm = pcm as *mut c_void;
                    let mut sink = AlsaSink { pcm, writei, recover, drain, drop: drop_fn, ch };
                    let last = std::cell::Cell::new(Instant::now());
                    let stop = || {
                        if STOP_WAIT.load(Ordering::SeqCst) { return true; }
                        if stop_on_pipewire && last.get().elapsed() >= Duration::from_millis(250) {
                            last.set(Instant::now());
                            if pipewire_up() { PIPEWIRE_UP.store(true, Ordering::SeqCst); return true; }
                        }
                        PIPEWIRE_UP.load(Ordering::SeqCst)
                    };
                    let cancel = || CANCEL.load(Ordering::SeqCst);
                    let st = stream(&mut sink, samples, wait_samples, ch, Crossfade::for_rate(rate), WRITE_CHUNK, &cancel, &stop);
                    (dev, st.xruns, st.ok, st.waited, st.wait_frames)
                })
            }).collect();
            hs.into_iter().map(|h| h.join().unwrap_or_else(|_| (String::from("?"), 0, false, false, 0))).collect()
        });
        // Close every PCM first so PipeWire/WirePlumber can have the cards the instant we are done.
        for o in &opened { close(o.pcm as *mut c_void); }
        let waited = results.iter().any(|r| r.3);
        WAIT_POSITION.store(results.iter().map(|r| r.4).max().unwrap_or(0), Ordering::SeqCst);
        if waited {
            let secs = results.iter().map(|r| r.4).max().unwrap_or(0) as f64 / rate.max(1) as f64;
            log!("chime: wait loop played {:.1} s of music, ended after {:.1} s ({})", secs, t_play.elapsed().as_secs_f64(),
                 if PIPEWIRE_UP.load(Ordering::SeqCst) { "PipeWire came up; card released for it" } else { "desktop painted / splash exiting" });
        }
        // Held for a long time: the real root's alsa-restore.service has probably set the user's volumes.
        let userspace_ran = waited && alsa_restore_done();
        for mut g in guards {
            let d = g.describe();
            let n = g.restore_with(userspace_ran);
            if !d.is_empty() { log!("chime: restored {n} control(s) of {d}"); }
            if !g.left_alone.is_empty() { log!("chime: left alone (changed by the system while we held the card{}): {}", if userspace_ran { "; alsa-restore ran" } else { "" }, g.left_alone.join(" ")); }
        }
        drop(mixers);
        let results: Vec<(String, u32, bool)> = results.into_iter().map(|(d, x, ok, _, _)| (d, x, ok)).collect();
        let bad: Vec<&String> = results.iter().filter(|(_, _, ok)| !ok).map(|(d, _, _)| d).collect();
        let xruns: u32 = results.iter().map(|(_, x, _)| x).sum();
        log!("chime: {xruns} underrun(s) ({} per device)", results.iter().map(|(d, x, _)| format!("{d}={x}")).collect::<Vec<_>>().join(" "));
        if !bad.is_empty() { log!("chime: playback error on {}", bad.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")); }
        let ok: Vec<String> = results.into_iter().filter(|(_, _, ok)| *ok).map(|(d, _, _)| d).collect();
        if ok.is_empty() { Err("playback failed on every device".into()) } else { Ok(ok) }
    }
}

static WAIT_POSITION: AtomicU64 = AtomicU64::new(0);
use std::sync::atomic::AtomicU64;

/// Find the graphical user's PipeWire server. Prefer a normal user over the GDM greeter.
fn pipewire_user() -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    let mut candidates: Vec<(u8, u32, u32)> = Vec::new();
    for e in std::fs::read_dir("/run/user").ok()?.flatten() {
        let Ok(uid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(md) = std::fs::metadata(e.path().join("pipewire-0")) else { continue };
        if md.uid() != uid { continue; }
        let mut rank = 3;
        if let Ok(sessions) = std::fs::read_dir("/run/systemd/sessions") {
            for s in sessions.flatten() {
                let Ok(text) = std::fs::read_to_string(s.path()) else { continue };
                let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("");
                if get("UID=") == uid.to_string() && matches!(get("TYPE="), "wayland" | "x11") {
                    let r = if get("CLASS=") == "user" { 0 } else if get("CLASS=") == "greeter" { 1 } else { 2 };
                    rank = rank.min(r);
                }
            }
        }
        // SAFETY: getpwuid returns a record owned by libc; copy gid before any other call.
        let gid = unsafe {
            let pw = libc::getpwuid(uid);
            if pw.is_null() { continue; }
            (*pw).pw_gid
        };
        candidates.push((rank, uid, gid));
    }
    candidates.sort();
    candidates.first().map(|&(_, uid, gid)| (uid, gid))
}

fn wireplumber_running(uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = std::fs::read_dir("/proc") else { return false };
    entries.flatten().any(|e| {
        let p = e.path();
        std::fs::read_to_string(p.join("comm")).map(|c| c.trim_end() == "wireplumber").unwrap_or(false)
            && std::fs::metadata(&p).map(|m| m.uid() == uid).unwrap_or(false)
    })
}

/// The hardware PCMs are already closed. Play the remaining wait music as a client of the
/// user's PipeWire, so WirePlumber owns the cards and the sound lasts until the desktop paints.
fn continue_through_pipewire(w: &Wav, position: u64) {
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let done = || STOP_WAIT.load(Ordering::SeqCst) || CANCEL.load(Ordering::SeqCst);
    if w.samples.is_empty() || w.channels == 0 { return; }
    if !std::path::Path::new("/usr/bin/pw-play").exists() {
        log!("chime: pw-play is not installed; wait music ends at PipeWire startup");
        return;
    }
    let Some((uid, gid)) = pipewire_user() else { return };
    let ready = Instant::now();
    while !wireplumber_running(uid) && ready.elapsed() < Duration::from_secs(3) && !done() {
        std::thread::sleep(Duration::from_millis(100));
    }
    if done() { return; }

    let args = ["--raw".to_string(), "--format".into(), "s16".into(),
                "--rate".into(), w.rate.to_string(), "--channels".into(), w.channels.to_string(),
                "--latency".into(), "100ms".into(), "-".into()];
    let mut c;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 && uid != 0 {
        c = Command::new("/usr/bin/setpriv");
        c.arg(format!("--reuid={uid}")).arg(format!("--regid={gid}")).arg("--clear-groups")
         .arg("--").arg("/usr/bin/pw-play");
    } else {
        c = Command::new("/usr/bin/pw-play");
    }
    let runtime = format!("/run/user/{uid}");
    c.args(args.iter())
     .env("XDG_RUNTIME_DIR", &runtime)
     .env_remove("PIPEWIRE_CONFIG_DIR")
     .current_dir("/")
     .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: only async-signal-safe prctl is called between fork and exec.
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => { log!("chime: could not start PipeWire playback: {e}"); return; }
    };
    let mut input = child.stdin.take().unwrap();
    let fd = input.as_raw_fd();
    // SAFETY: fd belongs to input and remains open.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK); }
        // Keep only a small amount of audio queued so the sound stops with the desktop.
        libc::fcntl(fd, libc::F_SETPIPE_SZ, 4096);
    }
    log!("chime: continuing wait music through PipeWire for uid {uid}");
    let ch = w.channels as usize;
    let frames = w.samples.len() / ch;
    let mut pos = (position as usize) % frames.max(1);
    let started = Instant::now();
    let mut written_frames = 0u64;
    let mut failed = false;
    while !done() {
        if matches!(child.try_wait(), Ok(Some(_))) { failed = true; break; }
        let n = (frames - pos).min(1024);
        let mut bytes = Vec::with_capacity(n * ch * 2);
        for sample in &w.samples[pos * ch..(pos + n) * ch] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        // PIPE_BUF is 4096 bytes; write complete frames in smaller pieces.
        let mut off = 0;
        while off < bytes.len() && !done() {
            let end = (off + 2048).min(bytes.len());
            // SAFETY: bytes[off..end] is valid for the duration of write.
            let rc = unsafe { libc::write(fd, bytes[off..].as_ptr() as *const c_void, end - off) };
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
        if failed { break; }
        pos = (pos + n) % frames;
        written_frames += n as u64;
    }
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    log!("chime: PipeWire wait music ended after {:.1} s ({:.1} s queued){}",
         started.elapsed().as_secs_f64(), written_frames as f64 / w.rate.max(1) as f64,
         if failed { "; PipeWire player exited" } else { "" });
}

#[cfg(test)]
mod tests {
    use super::*;
    struct FakeSink { out: Vec<i16>, ch: usize, drained: bool, dropped: bool, fail: Vec<i32>, recovered: u32, recover_ok: bool, pace: Duration }
    impl FakeSink {
        fn new(ch: usize, pace_ms: u64) -> FakeSink { FakeSink { out: Vec::new(), ch, drained: false, dropped: false, fail: Vec::new(), recovered: 0, recover_ok: true, pace: Duration::from_millis(pace_ms) } }
    }
    impl Sink for FakeSink {
        fn write(&mut self, buf: &[i16], frames: usize) -> Result<usize, i32> {
            if let Some(e) = self.fail.pop() { return Err(e); }
            if !self.pace.is_zero() { std::thread::sleep(self.pace); }
            self.out.extend_from_slice(&buf[..frames * self.ch]);
            Ok(frames)
        }
        fn recover(&mut self, _e: i32) -> bool { self.recovered += 1; self.recover_ok }
        fn drain(&mut self) { self.drained = true; }
        fn drop_now(&mut self) { self.dropped = true; }
    }
    fn no() -> bool { false }

    #[test]
    fn wait_music_crossfades_in_under_the_gong_tail_then_loops_seamlessly() {
        // 1 kHz stereo, 100-frame chunks: 400-frame gong, the music joins 200 frames before its end and fades
        // in over 100 frames; the 250-frame ramp is not a multiple of the chunk, so the wrap-around is exercised.
        let gong: Vec<i16> = vec![7; 400 * 2];
        let wait: Vec<i16> = (0..250).flat_map(|i| [i as i16 + 1, -(i as i16) - 1]).collect();
        let xf = Crossfade { overlap_frames: 200, fade_frames: 100 };
        let mut sink = FakeSink::new(2, 0);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let stop = || calls.fetch_add(1, Ordering::SeqCst) > 60;
        let st = stream(&mut sink, &gong, Some(&wait), 2, xf, 100, &no, &stop);
        assert!(st.ok && st.waited);
        assert_eq!(&sink.out[..400], &gong[..400], "gong untouched until the music joins");
        for i in 0..200 {
            let g = xf.gain(i);
            let expect = |c: usize| 7 + (wait[(i % 250) * 2 + c] as f32 * g).round() as i32;
            assert_eq!(sink.out[400 + i * 2] as i32, expect(0), "frame {i} of the crossfade: gong + faded music, no gap");
            assert_eq!(sink.out[400 + i * 2 + 1] as i32, expect(1));
        }
        assert_eq!(sink.out[400], 7, "music enters from silence (gain 0)");
        assert!(xf.gain(50) > 0.4 && xf.gain(50) < 0.6 && xf.gain(100) == 1.0);
        let music = &sink.out[800..];
        assert!(music.len() > 250 * 2 * 2, "looped more than once: {}", music.len());
        for (i, s) in music.iter().enumerate() { assert_eq!(*s, wait[(200 * 2 + i) % wait.len()], "sample {i} follows the loop with no gap or repeat"); }
        assert!(sink.dropped && !sink.drained, "loop ends with an immediate drop, never a drain");
    }

    #[test]
    fn crossfade_never_clips_and_stays_under_minus_one_dbfs() {
        let gong = vec![30000i16; 100 * 2];
        let wait = vec![30000i16; 50 * 2];
        let xf = Crossfade { overlap_frames: 100, fade_frames: 50 };
        let mixed = mix_tail(&gong, &wait, 2, 0, &xf);
        assert!(mixed.iter().all(|&s| s == 32767 || s == 30000 || (30000..=32767).contains(&s)), "saturates instead of wrapping");
        // the real files: gong tail (-33 dB RMS at the join) + wait (peak -12 dBFS) is far below -1 dBFS
        let real = Crossfade::for_rate(48000);
        assert_eq!(real.overlap_frames, 168_000);
        assert_eq!(real.fade_frames, 96_000);
    }

    #[test]
    fn wait_loop_stops_within_150ms() {
        // Real-time pacing (10 ms chunks at 48 kHz, 10 ms per write): flag the stop 1.3 s in (during
        // the loop) and measure how long stream() keeps going.
        let gong = vec![100i16; 480 * 10 * 2];
        let wait = vec![50i16; 480 * 40 * 2];
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let at: std::sync::Arc<std::sync::Mutex<Option<Instant>>> = Default::default();
        let (s2, a2) = (stop.clone(), at.clone());
        let th = std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(1300)); *a2.lock().unwrap() = Some(Instant::now()); s2.store(true, Ordering::SeqCst); });
        let mut sink = FakeSink::new(2, 10);
        let s3 = stop.clone();
        let xf = Crossfade { overlap_frames: 2400, fade_frames: 2400 };
        let st = stream(&mut sink, &gong, Some(&wait), 2, xf, 480, &no, &move || s3.load(Ordering::SeqCst));
        let done = Instant::now();
        th.join().unwrap();
        let lat = done.duration_since(at.lock().unwrap().unwrap());
        assert!(st.ok && st.waited && sink.dropped && !sink.drained);
        assert!(st.wait_frames > 0, "music was actually playing when stopped");
        assert!(lat < Duration::from_millis(150), "stopped {lat:?} after the signal");
    }

    #[test]
    fn stop_during_the_crossfade_drops_at_once() {
        let gong = vec![9i16; 400 * 2];
        let wait = vec![1i16; 100 * 2];
        let xf = Crossfade { overlap_frames: 300, fade_frames: 200 };
        let mut sink = FakeSink::new(2, 0);
        let n = std::cell::Cell::new(0);
        let stop = || { n.set(n.get() + 1); n.get() > 3 };   // false for the gong lead-in, then true
        let st = stream(&mut sink, &gong, Some(&wait), 2, xf, 100, &no, &stop);
        assert!(st.ok && st.waited && sink.dropped && !sink.drained);
        assert!(sink.out.len() < 400 * 2, "ended inside the gong tail: {}", sink.out.len());
    }

    #[test]
    fn stop_never_cuts_the_gong() {
        let gong = vec![9i16; 300 * 2];
        let wait = vec![1i16; 100 * 2];
        let mut sink = FakeSink::new(2, 0);
        let st = stream(&mut sink, &gong, Some(&wait), 2, Crossfade { overlap_frames: 200, fade_frames: 100 }, 100, &no, &|| true);
        assert!(st.ok && !st.waited);
        assert_eq!(sink.out, gong, "gong complete, no wait music");
        assert!(sink.drained && !sink.dropped);
    }

    #[test]
    fn no_wait_loop_is_the_old_gong_only_behavior() {
        let gong = vec![9i16; 250 * 2];
        let mut sink = FakeSink::new(2, 0);
        let st = stream(&mut sink, &gong, None, 2, Crossfade { overlap_frames: 200, fade_frames: 100 }, 100, &no, &|| false);
        assert!(st.ok && !st.waited && sink.drained && !sink.dropped);
        assert_eq!(sink.out, gong);
    }

    #[test]
    fn cancel_cuts_gong_and_skips_wait() {
        let gong = vec![9i16; 1000 * 2];
        let wait = vec![1i16; 100 * 2];
        let mut sink = FakeSink::new(2, 0);
        let n = std::cell::Cell::new(0);
        let cancel = || { n.set(n.get() + 1); n.get() > 3 };
        let st = stream(&mut sink, &gong, Some(&wait), 2, Crossfade { overlap_frames: 200, fade_frames: 100 }, 100, &cancel, &no);
        assert!(st.ok && !st.waited);
        assert!(sink.out.len() < gong.len(), "cut short");
    }

    #[test]
    fn xrun_is_counted_and_recovered_and_dead_device_reported() {
        let gong = vec![3i16; 200 * 2];
        let mut sink = FakeSink::new(2, 0);
        sink.fail = vec![libc::EPIPE];
        let st = stream(&mut sink, &gong, None, 2, Crossfade { overlap_frames: 200, fade_frames: 100 }, 100, &no, &no);
        assert!(st.ok && st.xruns == 1 && sink.recovered == 1);
        assert_eq!(sink.out, gong, "nothing lost or repeated across the recovery");
        let mut dead = FakeSink::new(2, 0);
        dead.fail = vec![libc::ENODEV]; dead.recover_ok = false;
        let st = stream(&mut dead, &gong, Some(&gong), 2, Crossfade { overlap_frames: 100, fade_frames: 50 }, 100, &no, &no);
        assert!(!st.ok);
    }

    #[test]
    fn latency_cascade_and_chunk() {
        assert_eq!(LATENCIES_US[0], 500_000);
        assert!(LATENCIES_US.windows(2).all(|w| w[0] > w[1]), "cascade descends");
        assert!(LATENCIES_US.contains(&200_000), "keeps the old 200 ms as a fallback");
        assert!((2048..=4096).contains(&WRITE_CHUNK));
        // simulated driver that rejects buffers over 250 ms: cascade picks 250 ms
        let driver_max = 250_000;
        assert_eq!(LATENCIES_US.iter().copied().find(|&l| l <= driver_max), Some(250_000));
        assert_eq!(LATENCIES_US.iter().copied().find(|&l| l <= 1_000_000), Some(500_000));
    }
    #[test]
    fn pcm_names_and_device_order() {
        assert_eq!(parse_playback_pcm("pcmC0D0p"), Some((0, 0)));
        assert_eq!(parse_playback_pcm("pcmC1D10p"), Some((1, 10)));
        assert_eq!(parse_playback_pcm("pcmC0D0c"), None);
        assert_eq!(parse_playback_pcm("controlC0"), None);
        assert_eq!(parse_playback_pcm("pcmCxD0p"), None);
        // Tower5810: PCH analog (card 0), two ATI HDMI cards (1, 2), C-Media USB (card 3)
        let pcms = [(1, 3, true), (2, 3, true), (0, 0, false), (3, 0, false), (1, 7, true)];
        assert_eq!(order_devices(&pcms), vec!["plughw:0,0", "plughw:3,0", "plughw:1,3", "plughw:1,7", "plughw:2,3", "default"]);
        assert_eq!(order_devices(&[]), vec!["default"]);
    }
    fn pcm(card: u32, dev: u32, hdmi: bool, connected: Option<bool>) -> Pcm { Pcm { card, dev, hdmi, connected } }
    #[test]
    fn select_all_plays_analog_usb_and_connected_hdmi() {
        // Tower5810 at 21:32: USB audio came up first; PCH analog + HDMI cards present
        let pcms = vec![pcm(0, 0, false, None), pcm(1, 0, false, None),
            pcm(2, 3, true, Some(true)), pcm(2, 7, true, Some(false)), pcm(2, 8, true, Some(false)),
            pcm(3, 3, true, Some(false)), pcm(3, 7, true, Some(false))];
        assert_eq!(select_all(&pcms), vec!["plughw:0,0", "plughw:1,0", "plughw:2,3"]);
        // ELD unknown on a card: its first HDMI PCM only
        let pcms = vec![pcm(0, 0, false, None), pcm(2, 7, true, None), pcm(2, 3, true, None)];
        assert_eq!(select_all(&pcms), vec!["plughw:0,0", "plughw:2,3"]);
        // only USB so far
        assert_eq!(select_all(&[pcm(1, 0, false, None)]), vec!["plughw:1,0"]);
        assert!(select_all(&[]).is_empty());
    }
    #[test]
    fn hdmi_index_from_info_or_device() {
        assert_eq!(hdmi_index("HDMI 0", 3), 0);
        assert_eq!(hdmi_index("HDMI 2", 8), 2);
        assert_eq!(hdmi_index("", 3), 0);
        assert_eq!(hdmi_index("", 7), 1);
        assert_eq!(hdmi_index("", 11), 5);
    }
    #[test]
    fn live_device_scan_reads_hdmi_state() {
        let v = read_pcms();
        for p in &v { if !p.hdmi { assert!(p.connected.is_none()); } }
        println!("{:?}", v);
    }
}

/// Set the moment play_all() is about to write its first samples (all devices open and configured),
/// so ammonite-splash --shutdown can start the CRT collapse in sync with crt-off.wav.
pub static PLAYING: AtomicBool = AtomicBool::new(false);

/// Play one WAV on every output right away (no settle window: at shutdown the cards are long probed and
/// PipeWire has exited), drained to the end. Thread result: whether any device played it.
pub fn play_now(path: PathBuf, device: Option<String>) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let wav = match crate::wav::load(&path) { Ok(w) => w, Err(e) => { log!("sound: {e}"); return false; } };
        let devs: Vec<String> = match device { Some(d) => vec![d], None => select_all(&read_pcms()) };
        if devs.is_empty() { log!("sound: no playback device"); return false; }
        match play_all(&wav, None, false, &devs) {
            Ok(p) => { log!("sound: played {} ({:.2} s) on {}", path.display(), wav.duration_secs(), p.join(", ")); true }
            Err(e) => { log!("sound: {e}"); false }
        }
    })
}
