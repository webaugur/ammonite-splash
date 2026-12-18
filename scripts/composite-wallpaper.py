#!/usr/bin/env python3
"""Composite the wizard animation over the Wild Potato Clan dark wallpaper.

themes/default/frames/NNNN.png are the wizard on black (the original frames + the sparkle tail from
gen-sparkle-loop.py). This writes themes/default/frames-landscape/NNNN.png: the same frames over
assets/wildpotato-dark.jpg (scaled to 1280x720, with a soft dark centre vignette so the wizard reads).

 * The wizard (solid character: body, hat, scroll, wand) is found per frame as a filled silhouette and
   kept exactly as drawn, with a 1 px soft edge. Its black outline is inside the silhouette.
 * Everything else (sparkles, the glowing name, light trails) is light on black, so it is added to the
   landscape with a screen blend: pure black shows the wallpaper, glows stay luminous, never boxed.
The wallpaper is identical in every frame, so the packed .amsa stores it once per keyframe.

Usage: python3 scripts/composite-wallpaper.py [THEME_DIR] [WALLPAPER]   (numpy, scipy, Pillow)
"""
import sys, os, glob
import numpy as np
from PIL import Image
from scipy import ndimage

theme = sys.argv[1] if len(sys.argv) > 1 else "themes/default"
wall = sys.argv[2] if len(sys.argv) > 2 else "assets/wildpotato-dark.jpg"
src, dst = os.path.join(theme, "frames"), os.path.join(theme, "frames-landscape")
os.makedirs(dst, exist_ok=True)
files = sorted(glob.glob(os.path.join(src, "[0-9][0-9][0-9][0-9].png")))
W, H = 1280, 720

wp = Image.open(wall).convert("RGB")
# cover-fit to 16:9 then scale
sw, sh = wp.size
tw, th = (sw, int(sw * 9 / 16)) if sw * 9 / 16 <= sh else (int(sh * 16 / 9), sh)
wp = wp.crop(((sw - tw) // 2, (sh - th) // 2, (sw - tw) // 2 + tw, (sh - th) // 2 + th)).resize((W, H), Image.LANCZOS)
wp = np.asarray(wp).astype(np.float32) / 255.0
yy, xx = np.mgrid[0:H, 0:W].astype(np.float32)
r = np.sqrt(((xx - W * 0.5) / (W * 0.62)) ** 2 + ((yy - H * 0.52) / (H * 0.70)) ** 2)
t = np.clip((r - 0.15) / 0.85, 0, 1); t = t * t * (3 - 2 * t)
wp = wp * (0.70 + 0.30 * t)[..., None]            # darker centre, full brightness toward the edges

def silhouette(rgb):
    nb = rgb.max(axis=2) > 14
    core = ndimage.binary_opening(nb, structure=np.ones((3, 3)), iterations=3)
    lab, n = ndimage.label(core)
    if n == 0: return np.zeros((H, W), np.float32)
    areas = ndimage.sum(core, lab, range(1, n + 1))
    keep = np.isin(lab, [i + 1 for i, a in enumerate(areas) if a >= 0.3 * areas.max() and a > 6000])
    keep = ndimage.binary_dilation(keep, structure=np.ones((3, 3)), iterations=6)   # pull the outline in
    keep = ndimage.binary_fill_holes(ndimage.binary_closing(keep, structure=np.ones((3, 3)), iterations=4))
    # the dilation also grabbed some empty black around the edge: trim back to what is not black
    keep = ndimage.binary_erosion(keep, structure=np.ones((3, 3)), iterations=4) | (keep & (nb | ndimage.binary_dilation(nb, iterations=3)))
    m = ndimage.gaussian_filter(keep.astype(np.float32), 1.0)
    return np.clip(m, 0, 1)

only = [int(a) for a in sys.argv[3:]] if len(sys.argv) > 3 else None
for f in files:
    k = int(os.path.basename(f)[:4])
    if only and k not in only: continue
    im = Image.open(f).convert("RGBA")
    a = np.asarray(im).astype(np.float32) / 255.0
    rgb = a[..., :3]
    m = silhouette(rgb)[..., None]
    screen = 1 - (1 - wp) * (1 - rgb)
    out = m * rgb + (1 - m) * screen
    Image.fromarray(np.clip(out * 255 + 0.5, 0, 255).astype(np.uint8)).save(os.path.join(dst, os.path.basename(f)), optimize=False)
print("composited", len(only) if only else len(files), "frames into", dst)

