//! Temporary unmute of output mixer switches, and raising of output volumes to max, while the
//! boot chime plays. Only switches that were muted are unmuted and only volumes below max are
//! raised; exactly those are put back to their original state afterwards.
use std::collections::{BTreeMap, BTreeSet};

/// Playback switches that control the speakers / headphones / line outputs.
pub const OUTPUT_SWITCHES: &[&str] = &["Master", "Speaker", "Speaker+LO", "Headphone", "Headset", "Front", "Surround",
    "Center", "LFE", "PCM", "Line Out", "Bass Speaker", "DAC", "Digital", "IEC958", "Playback"];

/// Input / feedback / boost controls that are never touched, even if their name contains an
/// output word (e.g. "Front Mic").
pub const EXCLUDED: &[&str] = &["mic", "capture", "loopback", "boost", "beep", "auto-mute", "aux", "line in", "input", "gain"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SwitchId { pub elem: String, pub index: u32, pub channel: i32 }

/// Abstract mixer so the save/unmute/restore logic is testable without hardware.
pub trait Mixer {
    /// All (element name, element index, channel) playback switches, with their current state.
    fn playback_switches(&mut self) -> Vec<(SwitchId, bool)>;
    fn set_playback_switch(&mut self, id: &SwitchId, on: bool) -> bool;
    /// All (element, index, channel) playback volumes: (current, max).
    fn playback_volumes(&mut self) -> Vec<(SwitchId, i64, i64)> { Vec::new() }
    fn set_playback_volume(&mut self, _id: &SwitchId, _v: i64) -> bool { false }
    /// Pick up changes other programs made since we last looked (ALSA caches control values).
    fn refresh(&mut self) {}
}

/// Is this element an output control (case-insensitive), and not an input/boost control?
/// A bare "Line" (a line input on many codecs) is not "Line Out".
pub fn is_output_switch(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    if n == "line" || EXCLUDED.iter().any(|x| n.contains(x)) { return false; }
    OUTPUT_SWITCHES.iter().any(|o| {
        let o = o.to_ascii_lowercase();
        n == o || n.strip_prefix(&o).map_or(false, |r| r.starts_with(' ') || r.starts_with('+'))
            || (o == "playback" && n.ends_with(" playback")) || (o == "iec958" && n.starts_with("iec958"))
    })
}

/// Volumes to raise to max temporarily: output controls currently below max.
pub fn plan_volumes(current: &[(SwitchId, i64, i64)]) -> Vec<(SwitchId, i64, i64)> {
    current.iter().filter(|(id, cur, max)| cur < max && is_output_switch(&id.elem)).cloned().collect()
}

/// Switches to unmute temporarily: allowlisted output switches that are muted.
pub fn plan(current: &[(SwitchId, bool)]) -> BTreeSet<SwitchId> {
    current.iter().filter(|(id, on)| !*on && is_output_switch(&id.elem)).map(|(id, _)| id.clone()).collect()
}

/// Remembers which switches it unmuted and restores exactly those to muted on drop.
pub struct TempUnmuteGuard<'a> {
    mixer: &'a mut dyn Mixer,
    pub changed: BTreeSet<SwitchId>,
    /// Volumes raised: id -> original value.
    pub raised: BTreeMap<SwitchId, i64>,
    /// Value each raised volume was set to (the card maximum).
    raised_to: BTreeMap<SwitchId, i64>,
    /// Controls the restore left alone because something else changed them while we held the card.
    pub left_alone: Vec<String>,
    done: bool,
}

impl<'a> TempUnmuteGuard<'a> {
    pub fn new(mixer: &'a mut dyn Mixer) -> TempUnmuteGuard<'a> {
        let current = mixer.playback_switches();
        let mut changed = BTreeSet::new();
        for id in plan(&current) {
            if mixer.set_playback_switch(&id, true) { changed.insert(id); }
        }
        let mut raised = BTreeMap::new();
        let mut raised_to = BTreeMap::new();
        for (id, cur, max) in plan_volumes(&mixer.playback_volumes()) {
            if mixer.set_playback_volume(&id, max) { raised_to.insert(id.clone(), max); raised.insert(id, cur); }
        }
        TempUnmuteGuard { mixer, changed, raised, raised_to, left_alone: Vec::new(), done: false }
    }

    /// Put back what we changed (idempotent), but never fight anyone else: this guard can be held for
    /// a minute while the desktop boots (alsa-restore.service, WirePlumber and the user set the real
    /// volumes in that time). A control is restored only if it still holds the value we set; if it
    /// differs, or if userspace_ran (alsa-restore has run since we raised it, so an equal value may
    /// be the saved state rather than ours), it is left alone. Returns how many controls were restored.
    pub fn restore_with(&mut self, userspace_ran: bool) -> usize {
        if self.done { return 0; }
        self.done = true;
        self.mixer.refresh();
        let cur_sw: BTreeMap<SwitchId, bool> = self.mixer.playback_switches().into_iter().collect();
        let cur_vol: BTreeMap<SwitchId, i64> = self.mixer.playback_volumes().into_iter().map(|(id, v, _)| (id, v)).collect();
        let mut n = 0;
        let ids: Vec<SwitchId> = self.changed.iter().cloned().collect();
        for id in ids {
            let ours = cur_sw.get(&id) == Some(&true);
            if ours && !userspace_ran { if self.mixer.set_playback_switch(&id, false) { n += 1; } }
            else { self.left_alone.push(format!("{},{}[{}]", id.elem, id.index, id.channel)); }
        }
        let vols: Vec<(SwitchId, i64)> = self.raised.iter().map(|(k, v)| (k.clone(), *v)).collect();
        for (id, orig) in vols {
            let ours = cur_vol.get(&id) == self.raised_to.get(&id);
            if ours && !userspace_ran { if self.mixer.set_playback_volume(&id, orig) { n += 1; } }
            else { self.left_alone.push(format!("{},{}[{}] vol", id.elem, id.index, id.channel)); }
        }
        n
    }

    /// Restore assuming nothing else touched the mixer except through the value check.
    pub fn restore(&mut self) -> usize { self.restore_with(false) }

    pub fn describe(&self) -> String {
        let mut names: BTreeMap<(&str, u32), Vec<String>> = BTreeMap::new();
        for id in &self.changed { names.entry((id.elem.as_str(), id.index)).or_default().push(id.channel.to_string()); }
        let sw = names.iter().map(|((n, i), ch)| format!("{n},{i}[{}]", ch.join(","))).collect::<Vec<_>>().join(" ");
        let mut out: Vec<String> = if sw.is_empty() { Vec::new() } else { vec![sw] };
        if !self.raised.is_empty() {
            let mut vols: BTreeMap<(&str, u32), Vec<String>> = BTreeMap::new();
            for (id, v) in &self.raised { vols.entry((id.elem.as_str(), id.index)).or_default().push(format!("{}:{v}", id.channel)); }
            out.push(format!("raised to max: {}", vols.iter().map(|((n, i), ch)| format!("{n},{i}[was {}]", ch.join(","))).collect::<Vec<_>>().join(" ")));
        }
        out.join("; ")
    }
}

impl Drop for TempUnmuteGuard<'_> {
    fn drop(&mut self) { self.restore(); }
}

// ---------------------------------------------------------------- ALSA backend

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};

type MixerOpen = unsafe extern "C" fn(*mut *mut c_void, c_int) -> c_int;
type MixerAttach = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
type MixerSelemReg = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> c_int;
type MixerFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type MixerFirst = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type ElemNext = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type ElemName = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type ElemIndex = unsafe extern "C" fn(*mut c_void) -> c_uint;
type SelemInt = unsafe extern "C" fn(*mut c_void) -> c_int;
type SelemChan = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type SelemGetSw = unsafe extern "C" fn(*mut c_void, c_int, *mut c_int) -> c_int;
type SelemSetSw = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
use std::ffi::c_long;
type PcmInfo = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type PcmInfoCard = unsafe extern "C" fn(*const c_void) -> c_int;

pub struct AlsaMixer {
    lib: libloading::Library,
    mixer: *mut c_void,
    pub card: String,
    elems: Vec<(*mut c_void, String, u32)>,
}

impl AlsaMixer {
    /// Find the card behind an open PCM and open its mixer. None if the card has no usable mixer.
    pub fn for_pcm(_lib_src: &libloading::Library, pcm: *mut c_void) -> Option<AlsaMixer> {
        // SAFETY: libasound is loaded; signatures match <alsa/mixer.h> and <alsa/pcm.h>.
        unsafe {
            let lib = libloading::Library::new("libasound.so.2").ok()?;
            let info_new: libloading::Symbol<unsafe extern "C" fn(*mut *mut c_void) -> c_int> = lib.get(b"snd_pcm_info_malloc\0").ok()?;
            let info_free: libloading::Symbol<unsafe extern "C" fn(*mut c_void)> = lib.get(b"snd_pcm_info_free\0").ok()?;
            let get_info: libloading::Symbol<PcmInfo> = lib.get(b"snd_pcm_info\0").ok()?;
            let get_card: libloading::Symbol<PcmInfoCard> = lib.get(b"snd_pcm_info_get_card\0").ok()?;
            let mut info: *mut c_void = std::ptr::null_mut();
            if info_new(&mut info) < 0 { return None; }
            let card = if get_info(pcm, info) >= 0 { get_card(info) } else { -1 };
            info_free(info);
            drop((info_new, info_free, get_info, get_card));
            if card < 0 { return None; }
            AlsaMixer::open(lib, &format!("hw:{card}"))
        }
    }

    pub fn open(lib: libloading::Library, card: &str) -> Option<AlsaMixer> {
        // SAFETY: as above.
        unsafe {
            let open: libloading::Symbol<MixerOpen> = lib.get(b"snd_mixer_open\0").ok()?;
            let attach: libloading::Symbol<MixerAttach> = lib.get(b"snd_mixer_attach\0").ok()?;
            let register: libloading::Symbol<MixerSelemReg> = lib.get(b"snd_mixer_selem_register\0").ok()?;
            let load: libloading::Symbol<MixerFn> = lib.get(b"snd_mixer_load\0").ok()?;
            let cname = CString::new(card).ok()?;
            let mut mixer: *mut c_void = std::ptr::null_mut();
            if open(&mut mixer, 0) < 0 || mixer.is_null() { return None; }
            let ok = attach(mixer, cname.as_ptr()) >= 0 && register(mixer, std::ptr::null_mut(), std::ptr::null_mut()) >= 0 && load(mixer) >= 0;
            drop((open, attach, register, load));
            let mut m = AlsaMixer { lib, mixer, card: card.to_string(), elems: Vec::new() };
            if !ok { return None; }
            m.collect();
            Some(m)
        }
    }

    fn collect(&mut self) {
        // SAFETY: mixer is loaded; iterating its element list.
        unsafe {
            let (Ok(first), Ok(next), Ok(name), Ok(index)) = (
                self.lib.get::<MixerFirst>(b"snd_mixer_first_elem\0"), self.lib.get::<ElemNext>(b"snd_mixer_elem_next\0"),
                self.lib.get::<ElemName>(b"snd_mixer_selem_get_name\0"), self.lib.get::<ElemIndex>(b"snd_mixer_selem_get_index\0")) else { return };
            let mut e = first(self.mixer);
            while !e.is_null() {
                let p = name(e);
                let n = if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() };
                self.elems.push((e, n, index(e)));
                e = next(e);
            }
        }
    }
}

impl Mixer for AlsaMixer {
    fn playback_switches(&mut self) -> Vec<(SwitchId, bool)> {
        let mut out = Vec::new();
        // SAFETY: element pointers come from this mixer's element list.
        unsafe {
            let (Ok(has_sw), Ok(enumerated), Ok(has_ch), Ok(mono), Ok(get)) = (
                self.lib.get::<SelemInt>(b"snd_mixer_selem_has_playback_switch\0"),
                self.lib.get::<SelemInt>(b"snd_mixer_selem_is_enumerated\0"),
                self.lib.get::<SelemChan>(b"snd_mixer_selem_has_playback_channel\0"),
                self.lib.get::<SelemInt>(b"snd_mixer_selem_is_playback_mono\0"),
                self.lib.get::<SelemGetSw>(b"snd_mixer_selem_get_playback_switch\0")) else { return out };
            for (e, name, index) in &self.elems {
                if has_sw(*e) == 0 || enumerated(*e) != 0 || !is_output_switch(name) { continue; }
                let channels: Vec<i32> = if mono(*e) != 0 { vec![0] } else { (0..=31).filter(|&c| has_ch(*e, c) != 0).collect() };
                for channel in channels {
                    let mut v: c_int = 0;
                    if get(*e, channel, &mut v) >= 0 {
                        out.push((SwitchId { elem: name.clone(), index: *index, channel }, v != 0));
                    }
                }
            }
        }
        out
    }

    fn refresh(&mut self) {
        type PollCount = unsafe extern "C" fn(*mut c_void) -> c_int;
        type PollFds = unsafe extern "C" fn(*mut c_void, *mut libc::pollfd, c_uint) -> c_int;
        // SAFETY: the mixer is open; events are only read when the control fds are readable, so this never blocks.
        unsafe {
            let (Ok(count), Ok(fds), Ok(handle)) = (
                self.lib.get::<PollCount>(b"snd_mixer_poll_descriptors_count "),
                self.lib.get::<PollFds>(b"snd_mixer_poll_descriptors "),
                self.lib.get::<MixerFn>(b"snd_mixer_handle_events ")) else { return };
            let n = count(self.mixer);
            if n <= 0 { return; }
            let mut pfds = vec![libc::pollfd { fd: -1, events: 0, revents: 0 }; n as usize];
            if fds(self.mixer, pfds.as_mut_ptr(), n as c_uint) < 0 { return; }
            if libc::poll(pfds.as_mut_ptr(), n as libc::nfds_t, 0) > 0 { handle(self.mixer); }
        }
    }

    fn set_playback_switch(&mut self, id: &SwitchId, on: bool) -> bool {
        let Some((e, _, _)) = self.elems.iter().find(|(_, n, i)| *n == id.elem && *i == id.index) else { return false };
        // SAFETY: e is an element of this mixer.
        unsafe {
            let Ok(set) = self.lib.get::<SelemSetSw>(b"snd_mixer_selem_set_playback_switch\0") else { return false };
            set(*e, id.channel, if on { 1 } else { 0 }) >= 0
        }
    }

    fn playback_volumes(&mut self) -> Vec<(SwitchId, i64, i64)> {
        type Range = unsafe extern "C" fn(*mut c_void, *mut c_long, *mut c_long) -> c_int;
        type GetVol = unsafe extern "C" fn(*mut c_void, c_int, *mut c_long) -> c_int;
        let mut out = Vec::new();
        // SAFETY: element pointers come from this mixer's element list.
        unsafe {
            let (Ok(has_vol), Ok(enumerated), Ok(has_ch), Ok(mono), Ok(range), Ok(get)) = (
                self.lib.get::<SelemInt>(b"snd_mixer_selem_has_playback_volume "),
                self.lib.get::<SelemInt>(b"snd_mixer_selem_is_enumerated "),
                self.lib.get::<SelemChan>(b"snd_mixer_selem_has_playback_channel "),
                self.lib.get::<SelemInt>(b"snd_mixer_selem_is_playback_mono "),
                self.lib.get::<Range>(b"snd_mixer_selem_get_playback_volume_range "),
                self.lib.get::<GetVol>(b"snd_mixer_selem_get_playback_volume ")) else { return out };
            for (e, name, index) in &self.elems {
                if has_vol(*e) == 0 || enumerated(*e) != 0 || !is_output_switch(name) { continue; }
                let (mut min, mut max): (c_long, c_long) = (0, 0);
                if range(*e, &mut min, &mut max) < 0 || max <= min { continue; }
                let channels: Vec<i32> = if mono(*e) != 0 { vec![0] } else { (0..=31).filter(|&c| has_ch(*e, c) != 0).collect() };
                for channel in channels {
                    let mut v: c_long = 0;
                    if get(*e, channel, &mut v) >= 0 {
                        out.push((SwitchId { elem: name.clone(), index: *index, channel }, v as i64, max as i64));
                    }
                }
            }
        }
        out
    }

    fn set_playback_volume(&mut self, id: &SwitchId, v: i64) -> bool {
        type SetVol = unsafe extern "C" fn(*mut c_void, c_int, c_long) -> c_int;
        let Some((e, _, _)) = self.elems.iter().find(|(_, n, i)| *n == id.elem && *i == id.index) else { return false };
        // SAFETY: e is an element of this mixer.
        unsafe {
            let Ok(set) = self.lib.get::<SetVol>(b"snd_mixer_selem_set_playback_volume ") else { return false };
            set(*e, id.channel, v as c_long) >= 0
        }
    }
}

impl Drop for AlsaMixer {
    fn drop(&mut self) {
        // SAFETY: closing the mixer we opened.
        unsafe {
            if let Ok(close) = self.lib.get::<MixerFn>(b"snd_mixer_close\0") { close(self.mixer); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake { state: BTreeMap<SwitchId, bool>, fail_set: bool, log: Vec<(SwitchId, bool)> }

    impl Fake {
        fn add(&mut self, elem: &str, ch: i32, on: bool) {
            self.state.insert(SwitchId { elem: elem.into(), index: 0, channel: ch }, on);
        }
        fn get(&self, elem: &str, ch: i32) -> bool { self.state[&SwitchId { elem: elem.into(), index: 0, channel: ch }] }
    }

    impl Mixer for Fake {
        fn playback_switches(&mut self) -> Vec<(SwitchId, bool)> { self.state.iter().map(|(k, v)| (k.clone(), *v)).collect() }
        fn set_playback_switch(&mut self, id: &SwitchId, on: bool) -> bool {
            if self.fail_set { return false; }
            self.state.insert(id.clone(), on);
            self.log.push((id.clone(), on));
            true
        }
    }

    fn pch() -> Fake {
        // Tower5810 card0 (Realtek HDA): Headphone muted, others on.
        let mut f = Fake::default();
        f.add("Master", 0, true);
        f.add("Headphone", 0, false); f.add("Headphone", 1, false);
        f.add("Speaker", 0, true); f.add("Speaker", 1, true);
        f.add("Line Out", 0, true); f.add("Line Out", 1, true);
        f.add("Front Mic", 0, false); f.add("Rear Mic", 0, false);
        f.add("Auto-Mute Mode", 0, false); f.add("Capture", 0, false);
        f
    }

    #[test]
    fn unmutes_only_muted_outputs_and_restores_them() {
        let mut f = pch();
        {
            let mut g = TempUnmuteGuard::new(&mut f);
            assert_eq!(g.changed.len(), 2);
            assert_eq!(g.describe(), "Headphone,0[0,1]");
            assert_eq!(g.restore(), 2);
            assert_eq!(g.restore(), 0, "idempotent");
        }
        assert!(!f.get("Headphone", 0) && !f.get("Headphone", 1), "restored to muted");
        assert!(f.get("Master", 0) && f.get("Speaker", 0) && f.get("Line Out", 1), "already-unmuted stay unmuted");
        assert!(!f.get("Front Mic", 0) && !f.get("Auto-Mute Mode", 0) && !f.get("Capture", 0), "non-output controls untouched");
        assert!(f.log.iter().all(|(id, _)| id.elem == "Headphone"), "only Headphone written: {:?}", f.log);
        assert_eq!(f.log.len(), 4);
    }

    #[test]
    fn unmuted_while_playing_and_restored_on_error_return() {
        let mut f = Fake::default();
        f.add("Speaker", 0, false); f.add("Mic", 0, false); f.add("Auto Gain Control", 0, true);
        let r: Result<(), &str> = (|| {
            let g = TempUnmuteGuard::new(&mut f);
            let unmuted_during_play = g.changed.len() == 1 && g.describe() == "Speaker,0[0]";
            drop(g);
            assert!(unmuted_during_play);
            Err("playback failed")
        })();
        assert!(r.is_err());
        assert!(!f.get("Speaker", 0), "restored after early error return");
        assert!(f.get("Auto Gain Control", 0));
    }

    #[test]
    fn panic_restores() {
        let mut f = pch();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = TempUnmuteGuard::new(&mut f);
            panic!("boom");
        }));
        assert!(res.is_err());
        assert!(!f.get("Headphone", 0) && !f.get("Headphone", 1));
    }

    #[test]
    fn failed_sets_are_not_recorded() {
        let mut g = pch();
        g.fail_set = true;
        { let guard = TempUnmuteGuard::new(&mut g); assert!(guard.changed.is_empty()); }
        assert!(!g.get("Headphone", 0));
    }

    #[test]
    fn allowlist() {
        for n in ["Master", "speaker", "Headphone", "Line Out", "PCM", "Front", "Headset", "Bass Speaker"] { assert!(is_output_switch(n), "{n}"); }
        for n in ["Auto-Mute Mode", "Capture", "Mic", "Front Mic", "Loopback Mixing", "Auto Gain Control"] { assert!(!is_output_switch(n), "{n}"); }
    }

    #[test]
    fn output_vs_input_filter() {
        for n in ["Master", "Speaker", "Speaker+LO", "Line Out", "Headphone", "PCM", "Front", "Surround", "Center", "LFE",
                  "Bass Speaker", "IEC958", "IEC958 Playback", "PCM Playback", "Digital", "DAC"] {
            assert!(is_output_switch(n), "{n} should be an output");
        }
        for n in ["Mic", "Front Mic", "Rear Mic", "Front Mic Boost", "Rear Mic Boost", "Capture", "Loopback Mixing",
                  "Auto-Mute Mode", "Line", "Aux", "Beep", "Auto Gain Control", "Input Source"] {
            assert!(!is_output_switch(n), "{n} should be excluded");
        }
    }

    struct VolFake { sw: Fake, vol: BTreeMap<SwitchId, (i64, i64)>, vlog: Vec<(SwitchId, i64)> }
    impl Mixer for VolFake {
        fn playback_switches(&mut self) -> Vec<(SwitchId, bool)> { self.sw.playback_switches() }
        fn set_playback_switch(&mut self, id: &SwitchId, on: bool) -> bool { self.sw.set_playback_switch(id, on) }
        fn playback_volumes(&mut self) -> Vec<(SwitchId, i64, i64)> { self.vol.iter().map(|(k, (c, m))| (k.clone(), *c, *m)).collect() }
        fn set_playback_volume(&mut self, id: &SwitchId, v: i64) -> bool {
            let e = self.vol.get_mut(id).unwrap(); e.0 = v; self.vlog.push((id.clone(), v)); true
        }
    }

    #[test]
    fn restore_leaves_alone_what_userspace_changed() {
        // We unmute Master and raise its volume; while we hold the card alsa-restore/WirePlumber set the
        // user's real volume (56) and re-muted Headphone. Restore must not touch either.
        let id = |e: &str, c: i32| SwitchId { elem: e.into(), index: 0, channel: c };
        let mut sw = Fake::default();
        sw.add("Master", 0, false); sw.add("Headphone", 0, false);
        let mut vol = BTreeMap::new();
        vol.insert(id("Master", 0), (0, 87)); vol.insert(id("Speaker", 0), (10, 87));
        let mut f = VolFake { sw, vol, vlog: Vec::new() };
        let mut g = TempUnmuteGuard::new(&mut f);
        assert_eq!(g.changed.len(), 2);
        assert_eq!(g.raised.len(), 2);
        // simulate the desktop setting its own state behind our back
        g.mixer.set_playback_volume(&id("Master", 0), 56);          // user's real volume
        g.mixer.set_playback_switch(&id("Headphone", 0), false);    // userspace muted it again
        let restored = g.restore();
        assert_eq!(restored, 2, "Master switch and Speaker volume were still ours: {:?}", g.left_alone);
        assert_eq!(g.left_alone.len(), 2, "{:?}", g.left_alone);
        drop(g);
        assert_eq!(f.vol[&id("Master", 0)].0, 56, "desktop volume kept, not zeroed");
        assert_eq!(f.vol[&id("Speaker", 0)].0, 10, "untouched control restored to its original");
        assert!(!f.sw.get("Master", 0), "still ours -> re-muted as before");
    }

    #[test]
    fn restore_after_userspace_ran_changes_nothing() {
        // alsa-restore ran while we held the card: even a value equal to ours may be the saved one.
        let id = |e: &str, c: i32| SwitchId { elem: e.into(), index: 0, channel: c };
        let mut sw = Fake::default();
        sw.add("Master", 0, false);
        let mut vol = BTreeMap::new();
        vol.insert(id("Master", 0), (0, 87));
        let mut f = VolFake { sw, vol, vlog: Vec::new() };
        let mut g = TempUnmuteGuard::new(&mut f);
        let before = g.mixer.playback_switches().len();
        assert_eq!(g.restore_with(true), 0);
        assert_eq!(g.left_alone.len(), 2);
        assert_eq!(g.restore_with(true), 0, "idempotent");
        drop(g);
        assert!(f.sw.get("Master", 0) && f.vol[&id("Master", 0)].0 == 87, "left exactly as userspace would find it");
        assert_eq!(before, 1);
    }

    #[test]
    fn raises_low_output_volumes_to_max_and_restores_originals() {
        // initrd state on Tower5810 card 0: Master muted, volumes at 0; inputs at 0 too.
        let mut sw = Fake::default();
        sw.add("Master", 0, false); sw.add("Headphone", 0, false);
        let mut vol = BTreeMap::new();
        let id = |e: &str, c: i32| SwitchId { elem: e.into(), index: 0, channel: c };
        vol.insert(id("Master", 0), (0, 87));
        vol.insert(id("Headphone", 0), (0, 87)); vol.insert(id("Headphone", 1), (40, 87));
        vol.insert(id("Speaker+LO", 0), (87, 87));
        vol.insert(id("PCM", 0), (252, 255));
        vol.insert(id("Front Mic", 0), (0, 31)); vol.insert(id("Capture", 0), (0, 30));
        let mut f = VolFake { sw, vol, vlog: Vec::new() };
        {
            let g = TempUnmuteGuard::new(&mut f);
            assert_eq!(g.changed.len(), 2);
            assert_eq!(g.raised.len(), 4, "{:?}", g.raised);
            assert!(g.describe().starts_with("Headphone,0[0] Master,0[0]; raised to max: "), "{}", g.describe());
        }
        assert_eq!(f.vol[&id("Master", 0)].0, 0);
        assert_eq!(f.vol[&id("Headphone", 1)].0, 40, "original restored, not max");
        assert_eq!(f.vol[&id("PCM", 0)].0, 252);
        assert_eq!(f.vol[&id("Front Mic", 0)].0, 0, "inputs untouched");
        assert!(!f.vlog.iter().any(|(i, _)| i.elem.contains("Mic") || i.elem == "Capture" || i.elem == "Speaker+LO"));
        assert!(!f.sw.get("Master", 0) && !f.sw.get("Headphone", 0), "switches re-muted");
    }
}
