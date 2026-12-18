# ammonite-splash

Lean, zero-flicker Rust boot splash (Plymouth replacement) for Ammonite / IndianaDell.

* **Output:** DRM/KMS dumb buffers via raw ioctls (double-buffered, page-flip), `/dev/fb0` fallback, or `--headless` / `--preview-dir` (no root).
* **Handoff:** `/run/ammonite-splash.sock` line protocol. `deactivate` stops the animation, leaves the last frame scanning out and drops DRM master so greetd/Mutter take over with no black flash; the splash then exits by itself as soon as the CRTC shows someone else's framebuffer. `quit` exits (restoring the console only if nobody took over).
* **Chime:** background thread waits up to 8 s for `/dev/snd/pcmC*D*p`, plays the WAV through `dlopen("libasound.so.2")` (falls back to `aplay`, silent if no card), then closes the PCM straight away so PipeWire gets it.
* **Muted outputs:** before playing, the chime looks at the mixer of the card it opened (snd_pcm_info_get_card -> hw:N)
  and temporarily unmutes the **playback switches** of Master, Speaker, Headphone, Headset, Front, PCM,
  Line Out and Bass Speaker that are currently muted (every channel that is present, mono switches included).
  Switches that were already on are left alone, and so are capture switches, mic playback switches and enums such as
  Auto-Mute Mode. After the PCM is drained and closed, exactly the switches it unmuted are set back to muted
  (TempUnmuteGuard, restored on drop). If the splash gets SIGTERM/SIGINT the chime stops early and restores;
  otherwise the process waits for the chime thread before exiting, so the restore always happens.
  Volumes are never changed. If the card has no usable mixer the chime just plays.
* **initrd:** `--daemon` / `AMMONITE_SPLASH_INITRD=1` re-execs as `@ammonite-splash` so systemd leaves it alive across `switch_root`.

## Control

```
ammonite-splash ctl ping            # ok running | ok deactivated
ammonite-splash ctl info            # ok state=... progress=... status=...
ammonite-splash ctl status "Mounting /home"
ammonite-splash ctl progress 40
ammonite-splash ctl deactivate
ammonite-splash ctl quit
```
(`ammonite-splash-ctl` is the same thing.)

## Themes

`/usr/share/ammonite-splash/themes/<name>/theme.json`:

| key | default | meaning |
|-----|---------|---------|
| `name` | "" | display name |
| `fps` | 30 | playback rate |
| `loop` | true | false = play once, hold the last frame until handoff |
| `loop_start` | 0 | frame a loop restarts from (intro + loop) |
| `background` | #000000 | fill colour around the animation |
| `fit` | contain | contain / center / integer / cover; aspect ratio is always kept |
| `max_fraction` | 1.0 | share of the screen the animation may fill |
| `max_scale` | none | cap on upscaling |
| `progress_bar`, `progress_color` | false, #ffffff | thin bar fed by `ctl progress` |
| `chime` | none | WAV in the theme dir (16-bit PCM; 48 kHz stereo recommended) |
| `frames` | required | PNGs (any colour type) or raw `.rgba`/`.bgra` (+ `raw_width`/`raw_height`) |
| `source`, `credits` | — | provenance, ignored by the renderer |

Chime order: `--chime PATH` > theme `chime` > `/usr/share/ammonite-splash/chime.wav`; `--no-chime` silences it.

### Make a theme from a video

```
ammonite-splash-import-video -c gong.wav -n "My Theme" clip.mp4 /usr/share/ammonite-splash/themes/mytheme
ammonite-splash theme-check mytheme
ammonite-splash --theme mytheme --preview-dir /tmp/preview --size 1920x1080 --no-chime
```
Options: `-r fps -s WxH -t secs -b #rrggbb -f fit -m frac -l (loop) -L N -c wav -n name -C credits`.

### Default theme

Animated Ammonite OS wizard (Disney-style, David's name in Cherokee with wand sparkles), made by Imogene: 120 frames, 1280x720, 24 fps, plays once and holds the last frame.
Chime: "Low Gong Hit" by Qvantor, CC0 1.0, Freesound #879271 (https://freesound.org/s/879271/).

## Enabling (nothing is switched on by install)

```
sudo systemctl enable ammonite-splash.service ammonite-splash-deactivate.service ammonite-splash-quit.service
sudo systemctl mask plymouth-start.service plymouth-quit.service plymouth-quit-wait.service
```
For the earliest frame, set `AMMONITE_SPLASH_INITRAMFS=yes` in `/etc/default/ammonite-splash` and run `sudo update-initramfs -u`.
Turn it off for one boot with `ammonite-splash=0` on the kernel command line. Undo: `systemctl disable` the three units and `unmask` Plymouth.


## 0.1.2: packed themes, DRM hot-swap, dracut

- **Packed animation (`frames.amsa`).** `ammonite-splash pack DIR [--threshold T] [--quantize Q] [--keyint N] [--strip]` turns a theme's frames into one file read with a single sequential read at boot: each frame is coded against the previous one (key frame every 30), unchanged pixels are skipped, changed pixels are stored as differences from their left neighbour and the stream is deflated. `theme.json` gets `"packed": "frames.amsa"`; loose PNG frames remain a fallback when the packed file is missing. The wizard theme packs to 8.2 MiB with `--threshold 16 --quantize 4` (max error 16/255 per channel; lossless is 38 MiB because the video source is noisy). `ammonite-splash-import-video` now packs automatically (`-k` keeps the PNGs, `-P` sets pack options).
- **Benchmark.** `ammonite-splash bench THEME --size 2560x1440` prints decode and decode+scale+compose ms/frame.
- **DRM hot-swap.** If the card goes away (ENODEV/ENXIO/EIO, node removed, as simpledrm does when amdgpu loads), the splash closes it, picks the new `/dev/dri/card*`, rebuilds buffers for its mode and keeps playing. A dead display at quit skips the handoff wait. Drivers without vblank (simpledrm, efidrm, vesadrm) are presented with SETCRTC only when the frame changes.
- **dracut.** `/usr/lib/dracut/modules.d/90ammonite-splash` starts `ammonite-splash-initrd.service` in a systemd initrd (process renamed `@ammonite-splash`, survives switch_root). Enable it with IndianaDell's `scripts/system/enable-ammonite-splash-initramfs.sh`.

## Shutdown / reboot: CRT power-off (0.1.9)

`ammonite-splash --shutdown` (run by `ammonite-splash-shutdown.service`; enable it with IndianaDell's `enable-ammonite-splash-shutdown.sh`) collapses the screen like a CRT switching off. The picture collapses vertically to a white-cyan beam (0.24 s), then horizontally to a dot (0.16 s), then the afterglow fades to black (0.18 s). `crt-off.wav` plays in sync on every sound card: relay click, falling flyback whine, static crackle, and a transformer thunk at 0.56 s. Then the display is powered off (connector DPMS Off), and an `@ammonite-splash` holder keeps DRM master until power-off. Console text is silenced (printk level 0, systemd status off, KD_GRAPHICS). Preview without root: `ammonite-splash --shutdown --preview-dir DIR`. Regenerate the sound with `scripts/gen-crt-off.py`.
