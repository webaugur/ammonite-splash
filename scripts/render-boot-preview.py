#!/usr/bin/env python3
"""Render a simulation of the 0.1.8 boot: wizard over the Wild Potato Clan wallpaper (intro + sparkle loop),
gong crossfading into the wait loop, then the wizard dissolves into the Ammonite desktop whose icons
teleport in. Audio is built with the same crossfade maths as src/chime.rs.

Usage: python3 scripts/render-boot-preview.py OUT.mp4     (numpy, Pillow, ffmpeg)
"""
import sys, os, glob, math, wave, subprocess, json, random
import numpy as np
from PIL import Image, ImageDraw, ImageFont, ImageFilter

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FRAMES = os.path.join(ROOT, "themes/default/frames-landscape")
W, H, FPS, SR = 1280, 720, 24, 48000
OUT = sys.argv[1]
theme = json.load(open(os.path.join(ROOT, "themes/default/theme.json")))
LOOP_FROM = theme["loop_from"]; NFR = len(glob.glob(FRAMES + "/[0-9][0-9][0-9][0-9].png"))

def frame_for(n):
    return n if n < NFR else LOOP_FROM + (n - NFR) % (NFR - LOOP_FROM)

def rd(path):
    w = wave.open(path); x = np.frombuffer(w.readframes(w.getnframes()), dtype="<i2").reshape(-1, w.getnchannels()).astype(np.float32) / 32768
    return x

# ---------------------------------------------------------------- audio
gong = rd(os.path.join(ROOT, "themes/default/chime.wav")); wait = rd(os.path.join(ROOT, "themes/default/wait.wav"))
OVERLAP, FADE = int(3.5 * SR), int(2.0 * SR)
xs = len(gong) - OVERLAP                      # wait music joins here (4.517 s)
T0 = xs / SR + 16.0                           # one full pass of wait.wav, then the desktop arrives
OUT_FADE = 1.0
ICON_T0, ICON_GAP, ICON_DUR, HOLD = T0 + 1.0, 0.18, 1.1, 2.5
ICONS = [("Home", "/usr/share/icons/Yaru/256x256@2x/places/user-home.png"),
         ("SDR++", os.path.expanduser("~/Applications/SDRPlusPlus/share/sdrpp/icons/sdrpp.png")),
         ("AbracaDABra", os.path.expanduser("~/Applications/AbracaDABra/share/icons/hicolor/512x512/apps/AbracaDABra.png")),
         ("LTspice", os.path.expanduser("~/.local/share/icons/hicolor/256x256/apps/B9E0_LTspice.0.png")),
         ("SigDigger", os.path.expanduser("~/.local/share/icons/hicolor/128x128/apps/sigdigger.png")),
         ("Steam", "/usr/share/icons/hicolor/256x256/apps/steam.png"),
         ("Rainbow Six Siege", os.path.expanduser("~/.local/share/icons/hicolor/256x256/apps/steam_icon_359550.png")),
         ("OpenWebRX", "/usr/share/icons/Yaru/256x256@2x/places/network-server.png"),
         ("Multiplex.FM Weather", os.path.expanduser("~/.local/share/icons/hicolor/512x512/apps/chrome-giphplbcdpobcaalajcadknbahhngcob-Default.png")),
         ("Thumper Resources", "/usr/share/icons/Yaru/256x256@2x/apps/net.nokyan.Resources.png"),
         ("Trash", "/usr/share/icons/Yaru/256x256@2x/places/user-trash.png")]
starts = [ICON_T0 + i * ICON_GAP for i in range(len(ICONS))]
END = starts[-1] + ICON_DUR + HOLD
total = int(math.ceil(END * SR))
mix = np.zeros((total, 2), np.float32)
mix[:len(gong)] += gong
n_wait = int((T0 + OUT_FADE) * SR) - xs
idx = (np.arange(n_wait) % len(wait))
g = np.ones(n_wait, np.float32)
g[:FADE] = np.sin(np.arange(FADE) / FADE * np.pi / 2) ** 2           # same sin^2 fade-in as chime.rs
fo0 = int(T0 * SR) - xs
g[fo0:] = np.cos(np.arange(n_wait - fo0) / (n_wait - fo0) * np.pi / 2) ** 2   # 1.0 s fade-out as the desktop arrives
mix[xs:xs + n_wait] += wait[idx] * g[:, None]
rng = np.random.default_rng(7)
for i, t in enumerate(starts):                                          # quiet transporter shimmer per icon
    n = int(0.9 * SR); u = np.arange(n) / n; tt = np.arange(n) / SR
    s = np.zeros(n)
    for k in range(6):
        f = (700 + 330 * k) * (1 + 1.6 * u); ph = rng.uniform(0, 6.28)
        s += np.sin(2 * np.pi * np.cumsum(f) / SR + ph) / (1 + 0.4 * k)
    s *= (np.sin(np.pi * u) ** 1.6) * (0.55 + 0.45 * np.sin(2 * np.pi * 13 * tt)) * 0.035
    pan = 0.35 + 0.3 * (i // 6)
    a = int(t * SR); mix[a:a + n, 0] += s * (1 - pan) * 1.4; mix[a:a + n, 1] += s * pan * 1.4
peak = float(np.abs(mix).max())
print("audio: %.1f s, peak %.1f dBFS, wait joins at %.3f s, desktop at %.3f s" % (total / SR, 20 * math.log10(peak), xs / SR, T0))
assert peak < 0.89, "peak above -1 dBFS"
wavp = OUT + ".audio.wav"
with wave.open(wavp, "wb") as w:
    w.setnchannels(2); w.setsampwidth(2); w.setframerate(SR); w.writeframes((np.clip(mix, -1, 1) * 32767).astype("<i2").tobytes())

# ---------------------------------------------------------------- desktop
def fnt(sz, bold=False):
    p = subprocess.run(["fc-match", "-f", "%{file}", "Cantarell:bold" if bold else "Cantarell"], capture_output=True, text=True).stdout
    try: return ImageFont.truetype(p, sz)
    except Exception: return ImageFont.load_default()
wp = Image.open(os.path.join(ROOT, "assets/wildpotato-dark.jpg")).convert("RGB")
sw, sh = wp.size; th = int(sw * 9 / 16)
wp = wp.crop((0, (sh - th) // 2, sw, (sh - th) // 2 + th)).resize((W, H), Image.LANCZOS)
desk = Image.new("RGBA", (W, H)); desk.paste(wp.convert("RGBA"))
bar = Image.new("RGBA", (W, 30), (10, 10, 12, 235)); desk.alpha_composite(bar, (0, 0))
d = ImageDraw.Draw(desk); f14 = fnt(14); f14b = fnt(14, True)
amm = Image.open(os.path.join(ROOT, "assets/com.webaugur.Ammonite.png")).convert("RGBA").resize((20, 20), Image.LANCZOS)
desk.alpha_composite(amm, (12, 5))
d.text((38, 5), "Applications", font=f14b, fill=(240, 240, 240)); d.text((142, 5), "Places", font=f14b, fill=(240, 240, 240))
clock = "Sat Dec 12  10:58 PM"; cw = d.textlength(clock, font=f14b)
d.text(((W - cw) / 2, 5), clock, font=f14b, fill=(245, 245, 245))
# tray: network, volume, power
x = W - 96
for k in range(3):
    d.arc((x + 2 + k * 3, 9 + k * 2, x + 20 - k * 3, 25 - k * 2 + 4), 200, 340, fill=(235, 235, 235), width=2)
d.ellipse((x + 9, 21, x + 13, 25), fill=(235, 235, 235))
x += 34
d.polygon([(x, 12), (x + 5, 12), (x + 11, 7), (x + 11, 23), (x + 5, 18), (x, 18)], fill=(235, 235, 235))
d.arc((x + 10, 9, x + 20, 21), 300, 60, fill=(235, 235, 235), width=2)
x += 34
d.arc((x + 3, 7, x + 17, 21), 300, 240, fill=(235, 235, 235), width=2); d.line((x + 10, 6, x + 10, 14), fill=(235, 235, 235), width=2)
desk_bar_only = desk.copy()
desk_rgb = np.asarray(desk.convert("RGB")).astype(np.float32) / 255
wp_rgb = np.asarray(wp).astype(np.float32) / 255
bar_delta_alpha = np.zeros((H, W, 1), np.float32); bar_delta_alpha[:30] = 1
# the desktop without the bar (what the splash dissolves into first), the bar fades in over it
desk_nobar = wp_rgb

CELLW, CELLH, ICON = 104, 108, 64
def tile_for(label, path):
    ic = Image.open(path).convert("RGBA"); ic.thumbnail((ICON, ICON), Image.LANCZOS)
    t = Image.new("RGBA", (CELLW, CELLH), (0, 0, 0, 0)); t.alpha_composite(ic, ((CELLW - ic.width) // 2, 6 + (ICON - ic.height) // 2))
    f = fnt(12); words = label
    while ImageDraw.Draw(t).textlength(words, font=f) > CELLW - 6 and len(words) > 4: words = words[:-2]
    if words != label: words = words.rstrip() + "..."
    lab = Image.new("RGBA", (CELLW, 22), (0, 0, 0, 0)); ld = ImageDraw.Draw(lab)
    tw = ld.textlength(words, font=f); pos = ((CELLW - tw) / 2, 3)
    sh_ = Image.new("RGBA", lab.size, (0, 0, 0, 0)); ImageDraw.Draw(sh_).text((pos[0] + 1, pos[1] + 1), words, font=f, fill=(0, 0, 0, 255))
    sh_ = sh_.filter(ImageFilter.GaussianBlur(1.6)); lab.alpha_composite(sh_); lab.alpha_composite(sh_)
    ImageDraw.Draw(lab).text(pos, words, font=f, fill=(255, 255, 255, 255)); t.alpha_composite(lab, (0, ICON + 12))
    a = np.asarray(t).astype(np.float32) / 255
    return a[..., :3], a[..., 3]
tiles = [tile_for(l, p) for l, p in ICONS]
pos = [(22 + (i // 6) * 112, 46 + (i % 6) * 110) for i in range(len(ICONS))]
CYAN, GOLD = np.array([0.45, 1.0, 0.95], np.float32), np.array([1.0, 0.85, 0.4], np.float32)

def ease(p): return p * p * (3 - 2 * p)
def teleport(i, p):
    rgb, a = tiles[i]; h, w = a.shape
    e = ease(p); sy = e * (h + 24) - 12
    ys = np.arange(h, dtype=np.float32)[:, None]
    vis = np.clip((sy - ys) / 7, 0, 1)                         # revealed from the top down
    rgb2, a2 = rgb.copy(), a.copy()
    band = np.where(np.abs(ys[:, 0] - sy) < 14)[0]
    for y in band:                                              # horizontal transporter jitter in the band
        s = int(round(3.5 * math.sin(y * 0.55 + p * 40) * (1 - p)))
        rgb2[y] = np.roll(rgb2[y], s, axis=0); a2[y] = np.roll(a2[y], s, axis=0)
    col = rgb2 * (a2 * vis)[..., None]; al = a2 * vis
    add = np.zeros((h, w, 3), np.float32)
    prof = np.exp(-((ys - sy) ** 2) / (2 * 4.0 ** 2))          # glowing scan band
    cx = np.exp(-((np.arange(w, dtype=np.float32)[None, :] - w / 2) ** 2) / (2 * 36.0 ** 2))
    col_t = CYAN * (1 - p) + GOLD * p
    add += (prof * (0.35 + 0.65 * cx))[..., None] * col_t * 0.95 * (1 - 0.5 * p)
    beam = np.where(ys < sy, np.exp(-((np.arange(w, dtype=np.float32)[None, :] - w / 2) ** 2) / (2 * 26.0 ** 2)) * 0.16 * (1 - e), 0)
    add += beam[..., None] * CYAN
    r = random.Random(100 + i)
    for k in range(40):                                         # rising sparkles
        px, py0, ph, vy = r.uniform(8, w - 8), r.uniform(10, h - 10), r.uniform(0, 0.6), r.uniform(10, 34)
        life = np.clip((p - ph) / 0.5, 0, 1)
        if life <= 0 or life >= 1: continue
        al_ = math.sin(math.pi * life) ** 1.5; cyc = CYAN if k % 3 else GOLD
        x0, y0 = int(px), int(py0 - vy * life)
        for dx, dy, wgt in ((0, 0, 1.0), (1, 0, .45), (-1, 0, .45), (0, 1, .45), (0, -1, .45), (2, 0, .2), (-2, 0, .2), (0, 2, .2), (0, -2, .2)):
            if 0 <= x0 + dx < w and 0 <= y0 + dy < h: add[y0 + dy, x0 + dx] += cyc * al_ * wgt
    flash = max(0.0, 1 - abs(p - 0.9) / 0.1) * 0.18
    add += flash * (al[..., None] > 0.3) * np.array([1, 1, 1], np.float32)
    lab_vis = np.clip((p - 0.72) / 0.28, 0, 1)
    labmask = (np.arange(h)[:, None] >= ICON + 10)
    col = np.where(labmask[..., None], rgb * (a * lab_vis)[..., None], col); al = np.where(labmask, a * lab_vis, al)
    return col, al, add

def frame_at(n, t, cache={}):
    if n not in cache:
        if len(cache) > 60: cache.clear()
        cache[n] = np.asarray(Image.open(os.path.join(FRAMES, "%04d.png" % (frame_for(n) + 1))).convert("RGB")).astype(np.float32) / 255
    return cache[n]

proc = subprocess.Popen(["ffmpeg", "-y", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "%dx%d" % (W, H), "-r", str(FPS), "-i", "-",
                         "-i", wavp, "-c:v", "libx264", "-preset", "medium", "-crf", "17", "-pix_fmt", "yuv420p", "-r", str(FPS),
                         "-c:a", "aac", "-b:a", "192k", "-ar", "48000", "-ac", "2", "-shortest", "-movflags", "+faststart", OUT], stdin=subprocess.PIPE)
nframes = int(END * FPS)
DISSOLVE = 1.2
for n in range(nframes):
    t = n / FPS
    if t < T0:
        img = frame_at(n, t)
    else:
        q = min(1.0, (t - T0) / DISSOLVE); q = ease(q)
        splash = frame_at(n, t)
        base = desk_nobar * (0.92 + 0.08 * q)
        img = splash * (1 - q) + base * q
        barq = ease(min(1.0, max(0.0, (t - T0 - 0.4) / 0.8)))
        img = img * (1 - barq * (desk_rgb - 0) * 0) if False else img
        full = desk_rgb * (0.92 + 0.08 * q)
        m = np.zeros((H, W, 1), np.float32); m[:30] = barq
        img = img * (1 - m) + full * m
        for i in range(len(ICONS)):
            p = (t - starts[i]) / ICON_DUR
            if p <= 0: continue
            x, y = pos[i]; h, w = tiles[i][1].shape
            if p >= 1:
                col, al = tiles[i][0] * tiles[i][1][..., None], tiles[i][1]; add = 0
            else:
                col, al, add = teleport(i, p)
            reg = img[y:y + h, x:x + w]
            img[y:y + h, x:x + w] = np.clip(reg * (1 - al[..., None]) + col + add, 0, 1)
    proc.stdin.write((np.clip(img, 0, 1) * 255 + 0.5).astype(np.uint8).tobytes())
proc.stdin.close(); proc.wait()
os.remove(wavp)
print("wrote", OUT, "%d frames, %.1f s" % (nframes, END))

