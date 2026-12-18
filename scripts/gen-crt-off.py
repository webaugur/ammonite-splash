#!/usr/bin/env python3
"""Synthesize themes/default/crt-off.wav (48 kHz stereo 16-bit): a CRT TV switching off, synced to the
ammonite-splash --shutdown animation (src/crt.rs: vertical collapse 0-0.24 s, horizontal 0.24-0.40 s,
dot afterglow 0.40-0.58 s). Deterministic (fixed seed). Usage: gen-crt-off.py [OUT.wav]

  t=0.000  power switch / relay click (+ a contact bounce at 11 ms)
  0-0.50   flyback whine: the 15.734 kHz horizontal oscillator sliding down as deflection collapses
           (15.7 kHz -> 4 kHz by 0.24 s, -> 500 Hz by 0.40 s, -> 150 Hz, gone by 0.50 s)
  0-0.30   soft EHT "whoomp" (120 -> 40 Hz) as the high voltage collapses
  0.05-1.2 HV static / corona crackle on the glass, densest while the picture collapses to the dot
  0.56     transformer THUNK as the dot snaps out: ~76 -> 62 Hz fundamental + 120 Hz body resonance
           + 180/240 Hz, 1.5 ms attack, crisp low-passed transient, ~55 ms decay (-40 dB at ~250 ms)
"""
import sys, wave
import numpy as np
SR = 48000
T_VERT, T_HORIZ, T_DOT = 0.24, 0.16, 0.18
END = T_VERT + T_HORIZ + T_DOT
THUNK_AT = END - 0.02
DUR = 1.20
n = int(DUR * SR); t = np.arange(n) / SR
rng = np.random.default_rng(5810)

def lp(x, fc):
    a = np.exp(-2 * np.pi * fc / SR); y = np.empty_like(x); s = 0.0
    for i in range(len(x)): s = (1 - a) * x[i] + a * s; y[i] = s
    return y
def hp(x, fc): return x - lp(x, fc)
def after(t0): return np.clip(t - t0, 0, None) * (t >= t0)

# click + bounce
click = np.zeros(n)
for t0, g in ((0.0, 1.0), (0.011, 0.4)):
    tt = after(t0); on = t >= t0
    burst = hp(rng.standard_normal(n), 1500) * np.exp(-tt / 0.0008) * on
    ring = np.sin(2 * np.pi * 3200 * tt) * np.exp(-tt / 0.004) * on
    click += g * (0.6 * burst + 0.5 * ring)
click *= 0.30 / max(1e-9, np.abs(click).max())

# flyback whine: piecewise geometric sweep
knots = [(0.0, 15734.0), (T_VERT, 4000.0), (T_VERT + T_HORIZ, 500.0), (0.50, 150.0)]
f = np.full(n, 150.0)
for (ta, fa), (tb, fb) in zip(knots, knots[1:]):
    m = (t >= ta) & (t < tb); u = (t[m] - ta) / (tb - ta); f[m] = fa * (fb / fa) ** u
ph = 2 * np.pi * np.cumsum(f) / SR
amp = np.interp(t, [0, 0.005, 0.20, 0.36, 0.50, DUR], [0, 0.05, 0.09, 0.07, 0, 0])
whine = sum(g * np.sin(k * ph) * (k * f < 20000) for k, g in ((1, 1.0), (2, 0.3), (3, 0.15)))
whine *= amp

# EHT whoomp
fw = 40 + 80 * np.exp(-t / 0.08)
whoomp = 0.12 * np.sin(2 * np.pi * np.cumsum(fw) / SR) * (1 - np.exp(-t / 0.01)) * np.exp(-t / 0.08)

# static crackle (sparse random clicks, random pan)
rate = np.where(t < 0.35, 450 * (t / 0.35) ** 1.5, 450 * np.exp(-(t - 0.35) / 0.25))
rate[t < 0.05] = 0
cl = np.zeros(n); cr = np.zeros(n)
ev = np.nonzero(rng.random(n) < rate / SR)[0]
noise = hp(rng.standard_normal(n + 200), 2500)
for i in ev:
    L = int(rng.uniform(0.0003, 0.0015) * SR); a = rng.lognormal(-2.6, 0.6); pan = rng.uniform(0.2, 0.8)
    seg = noise[i:i + L] * np.exp(-np.arange(L) / (L / 3)) * a
    seg = seg[: n - i]
    cl[i:i + len(seg)] += seg * (1 - pan) * 2; cr[i:i + len(seg)] += seg * pan * 2

# transformer thunk
tt = after(THUNK_AT); on = (t >= THUNK_AT).astype(float)
f0 = 62 + 14 * np.exp(-tt / 0.05)
body = (0.75 * np.sin(2 * np.pi * np.cumsum(f0 * on) / SR) * np.exp(-tt / 0.055)
        + 0.45 * np.sin(2 * np.pi * 120 * tt + 0.3) * np.exp(-tt / 0.040)
        + 0.18 * np.sin(2 * np.pi * 180 * tt) * np.exp(-tt / 0.025)
        + 0.08 * np.sin(2 * np.pi * 240 * tt) * np.exp(-tt / 0.018))
body *= (1 - np.exp(-tt / 0.0015)) * on
trans = 0.35 * lp(rng.standard_normal(n), 1800) * np.exp(-tt / 0.004) * on
trans *= 0.35 / max(1e-9, np.abs(trans).max())
thunk = np.tanh(1.6 * (body + trans)) / np.tanh(1.6)

mono = click + whine + whoomp + 0.9 * thunk
left, right = mono + cl, mono + cr
peak = max(np.abs(left).max(), np.abs(right).max())
g = 0.891 / peak  # -1 dBFS
left *= g; right *= g
fade = np.ones(n); k = int(0.03 * SR); fade[-k:] = np.linspace(1, 0, k)
st = (np.stack([left * fade, right * fade], 1) * 32767).round().clip(-32768, 32767).astype('<i2')
out = sys.argv[1] if len(sys.argv) > 1 else 'themes/default/crt-off.wav'
with wave.open(out, 'wb') as w:
    w.setnchannels(2); w.setsampwidth(2); w.setframerate(SR); w.writeframes(st.tobytes())
db = lambda x: 20 * np.log10(max(1e-9, np.abs(x).max() * g))
print("%s: %.2f s, %d crackle events; peaks dBFS: click %.1f, whine %.1f, whoomp %.1f, thunk %.1f (at %.3f s)"
      % (out, DUR, len(ev), db(click), db(whine), db(whoomp), db(0.9 * thunk), THUNK_AT))
