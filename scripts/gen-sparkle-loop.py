#!/usr/bin/env python3
"""Generate the wizard's sparkle-loop tail: frames 0121..0198 of themes/default/frames/.

The wizard video ends (frame 0120) with the wizard nearly still and the wand's crescent of sparkles
dissolving, so it cannot be looped as is. This builds a tail from the originals (never modified):
  * 30 ramp frames: the crescent trail from frame 0101 cross-fades back in over the final frame;
  * 48 loop frames (2 s at 24 fps): the crescent stays, and twinkling four-point stars (taken from the
    positions of the stars in the video) pulse over it, around the wand tip and around the Cherokee
    name. Every pulse completes a whole number of cycles in 48 frames, so the loop is seamless.
theme.json then says loop_from=150 (0-based index of the first loop frame).

Usage: python3 scripts/gen-sparkle-loop.py [THEME_DIR]   (numpy, scipy, Pillow)
"""
import sys, glob, os
import numpy as np
from PIL import Image
from scipy import ndimage

theme = sys.argv[1] if len(sys.argv) > 1 else "themes/default"
fd = os.path.join(theme, "frames")
RAMP, LOOP = 30, 48
base = np.asarray(Image.open(f"{fd}/0120.png").convert("RGB")).astype(np.float32)
trail = np.asarray(Image.open(f"{fd}/0101.png").convert("RGB")).astype(np.float32)
H, W, _ = base.shape
rng = np.random.default_rng(2026)

# crescent region: right of the wand tip, feathered on its left edge
X0, FEATHER = 1018, 10
mask = np.zeros((H, W), np.float32)
mask[90:530, X0:] = 1.0
mask[:, X0:X0 + FEATHER] *= np.linspace(0, 1, FEATHER)[None, :]
mask = mask[..., None]

lum = trail.mean(axis=2)
peak = (lum == ndimage.maximum_filter(lum, size=9)) & (lum > 200) & (trail[..., 1] > 185)
ys, xs = np.nonzero(peak & (mask[..., 0] > 0.99))
stars = []   # x, y, size, colour(rgb 0..1), cycles, phase, power
for x, y in zip(xs, ys):
    c = trail[y, x] / 255.0
    c = np.clip(c / max(c.max(), 1e-3), 0, 1) * 0.55 + 0.45
    stars.append((x, y, rng.uniform(5, 11), c, int(rng.choice([1, 2, 2, 3])), rng.uniform(0, 1), 3.0))
# extra glitter on the pink body of the crescent
body = (trail[..., 0] > 150) & (trail[..., 2] > 110) & (trail[..., 1] < 200) & (mask[..., 0] > 0.99)
by, bx = np.nonzero(body)
for i in rng.choice(len(by), 22, replace=False):
    stars.append((bx[i], by[i], rng.uniform(3, 6), np.array([1.0, 0.85, 0.95]), int(rng.choice([2, 3, 4])), rng.uniform(0, 1), 4.0))
# around the Cherokee name: faint stars at the glow's edge, plus the ones already in the picture
tl = base.mean(axis=2)
tpeak = (tl == ndimage.maximum_filter(tl, size=9)) & (tl > 120)
tys, txs = np.nonzero(tpeak[480:720, 740:1200])
for y, x in zip(tys + 480, txs + 740):
    if rng.random() < 0.35:
        stars.append((x, y, rng.uniform(5, 9), np.array([1.0, 0.95, 0.8]), int(rng.choice([1, 2])), rng.uniform(0, 1), 3.0))
for (x, y) in [(790, 545), (1140, 560), (1060, 705), (800, 700), (930, 520), (1100, 640), (770, 610)]:
    stars.append((x, y, rng.uniform(5, 9), np.array([1.0, 0.95, 0.8]), int(rng.choice([1, 2])), rng.uniform(0, 1), 3.0))
# wand tip: the brightest, pink-white, two crossed stars
TIP = (982, 167)

def star(canvas, x, y, size, col, a):
    if a <= 0.01: return
    s = size * (0.45 + 0.55 * a)
    R = int(s * 5 + 3)
    x0, x1, y0, y1 = max(0, x - R), min(W, x + R + 1), max(0, y - R), min(H, y + R + 1)
    if x0 >= x1 or y0 >= y1: return
    dy, dx = np.mgrid[y0 - y:y1 - y, x0 - x:x1 - x].astype(np.float32)
    core = np.exp(-(dx ** 2 + dy ** 2) / (2 * (0.28 * s) ** 2))
    sh = np.exp(-np.abs(dx) / (0.9 * s)) * np.exp(-(dy / (0.10 * s + 0.7)) ** 2)
    sv = np.exp(-np.abs(dy) / (0.9 * s)) * np.exp(-(dx / (0.10 * s + 0.7)) ** 2)
    v = a * (core + 0.9 * (sh + sv))
    canvas[y0:y1, x0:x1] += v[..., None] * np.asarray(col, np.float32)[None, None, :] * 255.0

def frame(k):
    # k: 0..RAMP+LOOP-1.  Loop phase is periodic with period LOOP, so loop frames repeat exactly.
    amp = 1.0 if k >= RAMP else (0.5 - 0.5 * np.cos(np.pi * k / RAMP))
    ph = ((k - RAMP) % LOOP) / LOOP
    img = base * (1 - mask * amp) + trail * (mask * amp)
    over = np.zeros_like(img)
    for (x, y, size, col, cyc, p0, pw) in stars:
        a = (0.5 + 0.5 * np.cos(2 * np.pi * (cyc * ph - p0))) ** pw
        star(over, int(x), int(y), size, col, a * amp)
    for cyc, off, sz in ((2, 0.0, 15.0), (1, 0.25, 9.0)):
        a = 0.45 + 0.55 * (0.5 + 0.5 * np.cos(2 * np.pi * (cyc * ph - off)))
        star(over, TIP[0], TIP[1], sz, np.array([1.0, 0.82, 0.95]), a * max(amp, 0.3))
    return np.clip(img + over, 0, 255).astype(np.uint8)

n = 0
for k in range(RAMP + LOOP):
    Image.fromarray(frame(k)).save(f"{fd}/{121 + k:04d}.png", optimize=False)
    n += 1
print(f"wrote {n} frames {121:04d}..{120 + n:04d} in {fd}; {len(stars)} twinkling stars; loop_from = {120 + RAMP}")

