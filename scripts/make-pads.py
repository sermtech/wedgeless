#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["numpy", "soundfile"]
# ///
"""Render Wedgeless ambient pads: one seamless-loop stereo 48 kHz float WAV per key.

Usage: uv run -q --script scripts/make-pads.py <output pads folder> [--name warm] [--seconds 40]

Own synthesis only (no samples): additive partials of root, fifth and octave
(no third, so it fits major and minor), low root around C2-B2, a few cents of
detune, slow amplitude movement whose periods divide the loop length exactly,
a soft low-passed noise layer, gentle stereo width. Every component is exactly
periodic over the loop, so the end meets the start with no click and no DC.

Contract for the files: docs/contracts/CORE-API.md section 11 "2026-11-30
player phase 4", the pad bullet (48 kHz float WAV, one per key).
"""

import argparse
import hashlib
import sys
import time
from pathlib import Path

import numpy as np
import soundfile as sf

RATE = 48000
KEYS = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"]
C2 = 65.40639  # Hz; B2 = C2 * 2^(11/12) = 123.47 Hz

# (ratio, relative amplitude, weight) per voice; fifth and octave get less weight.
VOICES = [
    (1.0, 1.00, [(1, 1.00), (2, 0.50), (3, 0.33), (4, 0.25), (5, 0.18), (6, 0.13)]),
    (1.5, 0.60, [(1, 1.00), (2, 0.50), (3, 0.30), (4, 0.20)]),   # fifth (3/2, no third)
    (2.0, 0.45, [(1, 1.00), (2, 0.45), (3, 0.25)]),              # octave
]
PAN_MAX = 0.30  # rad off centre; gentle width
LFO_CYCLES = [1, 2, 3, 5]  # periods T/m divide the loop length exactly
LFO_DEPTH = 0.25
NOISE_CUTOFF = 300.0  # Hz, soft 12 dB/oct one-pole shape


def rng_for(name: str, key: str) -> np.random.Generator:
    seed = int.from_bytes(hashlib.sha256(f"wedgeless-pad-{name}-{key}".encode()).digest()[:8], "little")
    return np.random.default_rng(seed)


def render_key(f0: float, seconds: float, rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    """Return (left, right) float64, exactly periodic over N samples, peak-scaled later."""
    n = int(round(seconds * RATE))
    t = np.arange(n) / RATE
    left = np.zeros(n)
    right = np.zeros(n)

    for ratio, weight, harmonics in VOICES:
        for h, hamp in harmonics:
            f_target = f0 * ratio * h
            # Detune a few cents, then quantise to a whole number of cycles per loop
            # so the sine is exactly periodic (quantisation error is well under a cent).
            cents = rng.uniform(-3.0, 3.0)
            f_det = f_target * 2.0 ** (cents / 1200.0)
            cycles = max(1, round(f_det * seconds))
            f_q = cycles / seconds
            phase = rng.uniform(0.0, 2.0 * np.pi)
            lfo_m = rng.choice(LFO_CYCLES)
            lfo = 1.0 + LFO_DEPTH * np.sin(2.0 * np.pi * lfo_m * t / seconds + rng.uniform(0.0, 2.0 * np.pi))
            pan = rng.uniform(-PAN_MAX, PAN_MAX)
            gl = np.cos(np.pi / 4.0 + pan)
            gr = np.sin(np.pi / 4.0 + pan)
            wave = weight * hamp * lfo * np.sin(2.0 * np.pi * f_q * t + phase)
            left += gl * wave
            right += gr * wave

    # Soft low-passed noise, periodic by construction (random one-sided spectrum).
    freqs = np.fft.rfftfreq(n, 1.0 / RATE)
    gain = 1.0 / (1.0 + (freqs / NOISE_CUTOFF) ** 2)
    gain[0] = 0.0  # no DC
    for chan in (left, right):
        spec = rng.standard_normal(n // 2 + 1) * np.exp(1j * rng.uniform(0.0, 2.0 * np.pi, n // 2 + 1))
        spec[0] = 0.0
        if n % 2 == 0:
            spec[-1] = abs(spec[-1])  # Nyquist bin must be real
        noise = np.fft.irfft(spec * gain, n=n)
        chan += 0.08 * noise / max(np.abs(noise).max(), 1e-12)

    # No DC, peak about -12 dBFS.
    mean = (left.mean() + right.mean()) / 2.0
    left -= mean
    right -= mean
    peak = max(np.abs(left).max(), np.abs(right).max())
    scale = 10.0 ** (-12.0 / 20.0) / peak
    return left * scale, right * scale


def main() -> int:
    ap = argparse.ArgumentParser(description="Render Wedgeless loop pads, one WAV per key.")
    ap.add_argument("out", help="output pads folder (never a library)")
    ap.add_argument("--name", default="warm")
    ap.add_argument("--seconds", type=float, default=40.0)
    args = ap.parse_args()

    out_dir = Path(args.out) / args.name
    out_dir.mkdir(parents=True, exist_ok=True)

    ok = True
    print(f"key  peak_dBFS  rms_dBFS  loop_step_vs_max_step          duration  render_ms")
    for i, key in enumerate(KEYS):
        t0 = time.perf_counter()
        rng = rng_for(args.name, key)
        left, right = render_key(C2 * 2.0 ** (i / 12.0), args.seconds, rng)
        n = len(left)
        render_ms = (time.perf_counter() - t0) * 1000.0

        # Check 1: the step across the loop point is no larger than the largest step inside.
        worst = 0.0
        for chan in (left, right):
            loop_step = abs(chan[0] - chan[-1])
            max_step = np.abs(np.diff(chan)).max()
            worst = max(worst, loop_step - max_step)
        # Check 2: peak below -10 dBFS.
        peak = max(np.abs(left).max(), np.abs(right).max())
        rms = np.sqrt((left ** 2).mean() + (right ** 2).mean()) / np.sqrt(2.0)
        if worst > 0.0 or peak >= 10.0 ** (-10.0 / 20.0):
            print(f"FAIL {key}: loop_step-max_step={worst:.3e}, peak={20*np.log10(peak):.2f} dBFS")
            ok = False
            continue

        sf.write(out_dir / f"{key}.wav", np.stack([left, right], axis=1), RATE, subtype="FLOAT")
        peak_db = 20.0 * np.log10(peak)
        rms_db = 20.0 * np.log10(rms)
        ls = abs(left[0] - left[-1]); rs = abs(right[0] - right[-1])
        ms = max(np.abs(np.diff(left)).max(), np.abs(np.diff(right)).max())
        print(f"{key:<4} {peak_db:8.2f}  {rms_db:8.2f}  loop {max(ls,rs):.2e} vs max {ms:.2e}  "
              f"{n / RATE:7.2f}s  {render_ms:8.0f}")

    if not ok:
        print("warning: pad checks failed; refusing to finish", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
