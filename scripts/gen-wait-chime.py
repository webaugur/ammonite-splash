#!/usr/bin/env python3
"""Generate themes/default/wait.wav: a seamless 16 s "waiting for the desktop" loop.

Original composition (A minor, 120 BPM, 8 bars): a dark saw-bass pulse over a sub drone, a metallic
clock tick on every beat with a softer tock on the off-eighths (so you can hear the machine is
alive), a detuned plucked arpeggio with a ping-pong echo, and a sparse falling lead, all through
a dark reverb and slow tape warble. It borrows only the *feel* of a quiz-show countdown (ticking
pulse, minor-key tension), not any melody.

The loop is seamless because every source and every effect modulation repeats exactly every 16 s;
we render four loops and keep the third, so reverb/echo tails from the previous pass are already in it.

Usage: python3 scripts/gen-wait-chime.py [OUT.wav]   (needs numpy and scipy)
Output: 48 kHz, 16-bit, stereo (same format as chime.wav, so it plays on the same open ALSA streams).
"""
import sys, wave
import numpy as np
from scipy import signal

SR = 48000
BPM = 120
BEAT = 60.0 / BPM
BEATS = 32
LOOP = BEATS * BEAT            # 16 s
NL = 4                         # loops rendered; the third one is kept
N = int(SR * LOOP)
TOTAL = N * NL
rng = np.random.default_rng(1984)
L = np.zeros(TOTAL)
R = np.zeros(TOTAL)

def mtof(m): return 440.0 * 2 ** ((m - 69) / 12.0)
def saw(ph): return 2.0 * (ph % 1.0) - 1.0
def lp(x, fc, order=2): return signal.lfilter(*signal.butter(order, fc / (SR / 2), "low"), x)
def hp(x, fc, order=2): return signal.lfilter(*signal.butter(order, fc / (SR / 2), "high"), x)

def place(buf, start, sig, gain=1.0):
    end = min(len(buf), start + len(sig))
    if start < end: buf[start:end] += sig[: end - start] * gain

# ---- score -------------------------------------------------------------
# bar -> (bass midi, arpeggio chord tones)
AM = (45, [57, 60, 64, 69]); BB = (46, [58, 62, 65, 70]); E = (40, [56, 59, 64, 68]); F = (41, [57, 60, 65, 69])
BARS = [AM, AM, BB, E, AM, F, BB, E]
ARP = [0, 2, 1, 3, 2, 3, 1, 2]                 # one chord-tone index per eighth note
LEAD = {0: [(76, 2), (74, 1), (72, 5)], 2: [(74, 2), (72, 1), (70, 5)],
        4: [(81, 2), (79, 1), (76, 5)], 6: [(74, 2), (73, 1), (70, 5)]}   # bar -> (midi, beats)

bass_bus = np.zeros(TOTAL); pad_bus = np.zeros(TOTAL)
arp_l = np.zeros(TOTAL); arp_r = np.zeros(TOTAL)
lead_bus = np.zeros(TOTAL); tick_l = np.zeros(TOTAL); tick_r = np.zeros(TOTAL)

def env_pluck(n, decay, attack=0.003):
    t = np.arange(n) / SR
    return np.minimum(t / attack, 1.0) * np.exp(-t / decay)

NOISE = rng.standard_normal((BEATS, int(0.09 * SR)))   # same click texture every pass, so the loop is exactly periodic
for loop in range(NL):
    for bar, (root, tones) in enumerate(BARS):
        bar_start = int((loop * BEATS + bar * 4) * BEAT * SR)
        for e8 in range(8):
            s = bar_start + int(e8 * BEAT / 2 * SR)
            # bass pulse (octave 2, saw: audible on small speakers through its harmonics)
            n = int(0.30 * SR); ph = np.arange(n) / SR * mtof(root)
            acc = 1.0 if e8 % 2 == 0 else 0.62
            place(bass_bus, s, (saw(ph) + 0.5 * saw(ph * 1.003)) * env_pluck(n, 0.16), 0.55 * acc)
            # plucked arpeggio, two detuned saws
            f = mtof(tones[ARP[e8]]); n = int(0.5 * SR); t = np.arange(n) / SR
            sig = (saw(t * f * 1.0045) + saw(t * f / 1.0045)) * env_pluck(n, 0.17)
            pan = 0.5 + 0.35 * np.sin(e8 * 1.3 + bar)
            place(arp_l, s, sig, (1 - pan) * 0.30); place(arp_r, s, sig, pan * 0.30)
        # sub drone: root an octave down + fifth above, one long swell per bar
        n = int(4 * BEAT * SR); t = np.arange(n) / SR
        sw = np.sin(np.pi * t / (4 * BEAT)) ** 0.5
        drone = (np.sin(2 * np.pi * mtof(root - 12) * t) * 0.9 + saw(t * mtof(root)) * 0.25 + saw(t * mtof(root + 7) * 1.002) * 0.12) * sw
        place(pad_bus, bar_start, drone, 0.5)
        for (m, beats) in [(0, 0)]:
            pass
        if bar in LEAD:
            pos = bar_start
            for (m, beats) in LEAD[bar]:
                n = int((beats * BEAT + 0.4) * SR); t = np.arange(n) / SR
                vib = 1 + 0.004 * np.sin(2 * np.pi * 5.5 * t) * np.minimum(t / 0.4, 1)
                f = mtof(m)
                sig = (np.sin(2 * np.pi * f * vib * t * 1.0029) + np.sin(2 * np.pi * f * vib * t / 1.0029)
                       + 0.25 * np.sin(2 * np.pi * 2 * f * vib * t)) * 0.5
                body = np.minimum(t / 0.09, 1) * np.where(t < beats * BEAT, 1.0, np.exp(-(t - beats * BEAT) / 0.12))
                place(lead_bus, pos, sig * body, 0.22)
                pos += int(beats * BEAT * SR)
    # clock: tick on every beat, softer tock on the off-eighths
    for b in range(BEATS):
        s = int((loop * BEATS + b) * BEAT * SR)
        n = int(0.09 * SR); t = np.arange(n) / SR
        tick = (0.6 * np.sin(2 * np.pi * 2400 * t) + 0.4 * np.sin(2 * np.pi * 3710 * t)) * np.exp(-t / 0.012)
        tick += hp(NOISE[b], 5000, 2) * 0.5 * np.exp(-t / 0.004)
        accent = 1.25 if b % 4 == 0 else 1.0
        pan = 0.4 if b % 2 == 0 else 0.6
        place(tick_l, s, tick, (1 - pan) * 0.9 * accent); place(tick_r, s, tick, pan * 0.9 * accent)
        s2 = s + int(BEAT / 2 * SR); n = int(0.07 * SR); t = np.arange(n) / SR
        tock = (0.6 * np.sin(2 * np.pi * 1450 * t) + 0.4 * np.sin(2 * np.pi * 2210 * t)) * np.exp(-t / 0.018)
        place(tick_l, s2, tock, 0.30 * pan); place(tick_r, s2, tock, 0.30 * (1 - pan))

# ---- sound shaping ------------------------------------------------------
bass = lp(bass_bus, 900, 2)
pad = lp(pad_bus, 500, 2)
arp_l = lp(arp_l, 2800, 2); arp_r = lp(arp_r, 2800, 2)

# ping-pong echo on the arpeggio (dotted eighth, loop-periodic)
d = int(0.75 * BEAT * SR)
ech_l = np.zeros(TOTAL); ech_r = np.zeros(TOTAL)
for k in range(1, 6):
    g = 0.5 ** k
    src_l, src_r = (arp_l, arp_r) if k % 2 == 0 else (arp_r, arp_l)
    ech_l[k * d:] += src_l[: TOTAL - k * d] * g
    ech_r[k * d:] += src_r[: TOTAL - k * d] * g
arp_l = arp_l + ech_l * 0.8; arp_r = arp_r + ech_r * 0.8

dry_l = bass + pad + arp_l + lead_bus + tick_l
dry_r = bass + pad + arp_r + lead_bus + tick_r

# dark synthetic reverb (3.4 s) on arp, lead and a little of the clock
rt = 3.4; n_ir = int(rt * SR * 1.1); t_ir = np.arange(n_ir) / SR
ir_l = lp(rng.standard_normal(n_ir), 3200, 2) * np.exp(-6.9 * t_ir / rt)
ir_r = lp(rng.standard_normal(n_ir), 3200, 2) * np.exp(-6.9 * t_ir / rt)
pre = int(0.03 * SR); ir_l = np.concatenate([np.zeros(pre), ir_l]); ir_r = np.concatenate([np.zeros(pre), ir_r])
ir_l /= np.sqrt(np.sum(ir_l ** 2)); ir_r /= np.sqrt(np.sum(ir_r ** 2))
send = (arp_l + arp_r) * 0.5 + lead_bus + (tick_l + tick_r) * 0.25
wet_l = signal.fftconvolve(send, ir_l)[:TOTAL]; wet_r = signal.fftconvolve(send, ir_r)[:TOTAL]
out_l = dry_l + wet_l * 0.55; out_r = dry_r + wet_r * 0.55

# slow tape warble: delay modulated with whole numbers of cycles per loop (0.5 Hz wow, 6.25 Hz flutter)
tt = np.arange(TOTAL) / SR
wob = (0.0011 * np.sin(2 * np.pi * 0.5 * tt) + 0.00006 * np.sin(2 * np.pi * 6.25 * tt)) * SR
idx = np.arange(TOTAL) + wob + 0.002 * SR
out_l = np.interp(idx, np.arange(TOTAL), out_l); out_r = np.interp(idx + 3, np.arange(TOTAL), out_r)

out_l = hp(out_l, 45, 2); out_r = hp(out_r, 45, 2)
out_l = np.tanh(out_l * 1.1); out_r = np.tanh(out_r * 1.1)

# keep loop #3 (index 2); #4 only exists to prove periodicity
seg = lambda x, k: x[k * N:(k + 1) * N]
a_l, a_r, b_l, b_r = seg(out_l, 2), seg(out_r, 2), seg(out_l, 3), seg(out_r, 3)
m = int(N * 0.9)
period_err = max(np.abs(a_l[:m] - b_l[:m]).max(), np.abs(a_r[:m] - b_r[:m]).max())
x = np.stack([a_l, a_r], axis=1)
# loudness: RMS about -21 dBFS (the gong is -19.7 dBFS RMS but one short peak), never above -3 dBFS peak
x *= 10 ** (-21.0 / 20) / np.sqrt(np.mean(x ** 2))
x *= min(1.0, 10 ** (-3.0 / 20) / np.abs(x).max())
peak_db = 20 * np.log10(np.abs(x).max())
step = np.sqrt(np.mean(np.diff(x, axis=0) ** 2))
# the real wrap: last sample of this loop -> first sample of the next (render's own continuation)
nxt = np.stack([b_l[0], b_r[0]]) * (x.max() / max(np.abs(np.stack([a_l, a_r], axis=1)).max(), 1e-9))
wrap = np.abs(x[0] - x[-1]).max()
print('seamless check: |first-last| %.4f, rms step %.4f' % (wrap, step))
pcm = np.round(x * 32767).astype("<i2")
out = sys.argv[1] if len(sys.argv) > 1 else "themes/default/wait.wav"
with wave.open(out, "wb") as w:
    w.setnchannels(2); w.setsampwidth(2); w.setframerate(SR); w.writeframes(pcm.tobytes())
rms = 20 * np.log10(np.sqrt(np.mean(x ** 2)))
print(f"wrote {out}: {N / SR:.1f} s, {SR} Hz, 16-bit stereo, {pcm.nbytes / 1e6:.2f} MB, peak {peak_db:.1f} dBFS, RMS {rms:.1f} dBFS")
print(f"loop check: periodicity error {period_err:.2e} (first 90% of loop vs the next pass)")
