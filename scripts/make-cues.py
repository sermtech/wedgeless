# /// script
# requires-python = ">=3.11"
# dependencies = ["numpy", "soundfile"]
# ///
"""Render a spoken cue pack for Wedgeless with the Windows (System.Speech) voices.

Windows voices are for your own use; a pack you ship needs a voice you have
the rights to, or your own recordings in the same folder layout.

Usage:
    uv run -q --script scripts/make-cues.py <output cues folder> [--name <pack>]
        [--voice <part of a voice name>] [--list-voices]

Writes one 48 kHz mono float WAV per word (silence trimmed, 5 ms kept at each
end, peak normalised to -6 dBFS) into <output>/<pack>/. Prints a table of
(word, seconds, peak) and exits 1 if a word is missing, too long or silent.
"""

import argparse
import os
import subprocess
import sys
import tempfile

import numpy as np
import soundfile as sf

SR = 48000
MAX_SECONDS = 2.0
PRE_CHORUS_MAX = 0.9
NUMBER_MAX = 0.45
PEAK_TARGET_DBFS = -6.0
TRIM_DB = -50.0
KEEP_SECONDS = 0.005  # silence kept at each end after trimming

NUM_WORDS = ["one", "two", "three", "four", "five", "six", "seven", "eight"]

# file name -> spoken text: the words the engine reads (wl-core cues.rs WORDS; CORE-API.md section 11, 2026-11-30 player
# phase 5). A first verse says "verse", and no other kind is numbered.
WORDS: list[tuple[str, str]] = [
    ("intro", "Intro"),
    ("verse", "Verse"),
    ("pre_chorus", "Pre-chorus"),
    ("chorus", "Chorus"),
    ("bridge", "Bridge"),
    ("interlude", "Interlude"),
    ("tag", "Tag"),
    ("vamp", "Vamp"),
    ("outro", "Outro"),
    ("custom", "Custom"),
] + [(f"verse-{n}", f"Verse {NUM_WORDS[n - 1]}") for n in range(2, 9)] + [
    (str(n), NUM_WORDS[n - 1]) for n in range(1, 9)
]

PS_SPEAK = (
    "Add-Type -AssemblyName System.Speech; "
    "$s = New-Object System.Speech.Synthesis.SpeechSynthesizer; "
    "if ($env:WL_VOICE -ne '') { $s.SelectVoice($env:WL_VOICE) }; "
    "$s.Rate = [int]$env:WL_RATE; "
    "$s.SetOutputToWaveFile($env:WL_OUT, "
    "[System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(48000, "
    "[System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen, "
    "[System.Speech.AudioFormat.AudioChannel]::Mono)); "
    "$s.Speak($env:WL_TEXT); $s.Dispose()"
)

PS_VOICES = (
    "Add-Type -AssemblyName System.Speech; "
    "$s = New-Object System.Speech.Synthesis.SpeechSynthesizer; "
    "$s.GetInstalledVoices() | ForEach-Object { "
    "$_.VoiceInfo.Name + '|' + $_.VoiceInfo.Culture + '|' + $_.VoiceInfo.Gender }"
)


def run_ps(command: str, env_extra: dict[str, str]) -> str:
    env = os.environ.copy()
    env.update(env_extra)
    r = subprocess.run(
        ["powershell", "-NoProfile", "-NonInteractive", "-Command", command],
        env=env,
        capture_output=True,
        text=True,
    )
    if r.returncode != 0:
        sys.stderr.write(r.stderr)
        raise RuntimeError("PowerShell failed")
    return r.stdout


def list_voices() -> list[str]:
    out = run_ps(PS_VOICES, {})
    return [line for line in out.splitlines() if line.strip()]


def speak(text: str, voice: str | None, rate: int, out_wav: str) -> None:
    run_ps(PS_SPEAK, {"WL_TEXT": text, "WL_VOICE": voice or "", "WL_RATE": str(rate), "WL_OUT": out_wav})


def load_mono(path: str) -> np.ndarray:
    data, sr = sf.read(path)
    if sr != SR:
        raise RuntimeError(f"{path}: sample rate {sr}, expected {SR}")
    if data.ndim > 1:
        data = data.mean(axis=1)
    return data.astype(np.float64)


def trim(data: np.ndarray) -> np.ndarray:
    thr = 10.0 ** (TRIM_DB / 20.0)
    above = np.flatnonzero(np.abs(data) > thr)
    if above.size == 0:
        raise RuntimeError("all samples below the trim threshold (silent)")
    keep = int(KEEP_SECONDS * SR)
    first = max(int(above[0]) - keep, 0)
    last = min(int(above[-1]) + keep, data.size)
    return data[first:last]


def normalise(data: np.ndarray) -> np.ndarray:
    peak = float(np.max(np.abs(data)))
    return data * (10.0 ** (PEAK_TARGET_DBFS / 20.0)) / peak


def spoken_seconds(text: str, voice: str | None, rate: int, wav: str) -> float:
    """Length of the word as it will be written: spoken, trimmed, in seconds."""
    speak(text, voice, rate, wav)
    return trim(load_mono(wav)).size / SR


def pick_rate(voice: str | None, tmp: str) -> int:
    """Slowest SAPI rate (0..10) that keeps every probe inside its limit."""
    probes = [("Pre-chorus", PRE_CHORUS_MAX)] + [(w, NUMBER_MAX) for w in NUM_WORDS]
    wav = os.path.join(tmp, "probe.wav")
    for rate in range(0, 11):
        if all(spoken_seconds(text, voice, rate, wav) < limit for text, limit in probes):
            return rate
    raise RuntimeError("no SAPI rate meets the duration limits")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("output", nargs="?", help="output cues folder")
    ap.add_argument("--name", default="default", help="pack name (subfolder)")
    ap.add_argument("--voice", default=None, help="part of a voice name")
    ap.add_argument("--list-voices", action="store_true", help="list installed voices and exit")
    args = ap.parse_args()

    voices = list_voices()
    if args.list_voices:
        for line in voices:
            name, culture, gender = line.split("|")
            print(f"{name}  {culture}  {gender}")
        return 0

    if not args.output:
        ap.error("output cues folder is required")

    voice = None
    if args.voice:
        matches = [v for v in voices if args.voice.lower() in v.split("|")[0].lower()]
        if not matches:
            print(f"no installed voice matches {args.voice!r}", file=sys.stderr)
            return 1
        voice = matches[0].split("|")[0]

    out_dir = os.path.join(args.output, args.name)
    os.makedirs(out_dir, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="wl-cues-") as tmp:
        try:
            rate = pick_rate(voice, tmp)
        except RuntimeError as e:
            print(f"cannot choose a speaking rate: {e}", file=sys.stderr)
            return 1
        print(f"voice: {voice or 'system default'}  rate: {rate}  pack: {out_dir}")

        rows: list[tuple[str, float, float, list[str]]] = []
        for word, text in WORDS:
            problems: list[str] = []
            wav = os.path.join(tmp, "word.wav")
            try:
                speak(text, voice, rate, wav)
                data = trim(load_mono(wav))
                data = normalise(data)
                if data.size / SR > MAX_SECONDS:
                    problems.append(f"too long ({data.size / SR:.2f} s)")
                if word == "pre_chorus" and data.size / SR >= PRE_CHORUS_MAX:
                    problems.append(f"pre_chorus not under {PRE_CHORUS_MAX} s")
                if word in [str(n) for n in range(1, 9)] and data.size / SR >= NUMBER_MAX:
                    problems.append(f"number not under {NUMBER_MAX} s")
                out = os.path.join(out_dir, f"{word}.wav")
                sf.write(out, data.astype(np.float32), SR, subtype="FLOAT")
                peak_db = 20.0 * np.log10(float(np.max(np.abs(data))))
                rows.append((word, data.size / SR, peak_db, problems))
            except Exception as e:  # report the word, keep rendering
                rows.append((word, 0.0, float("-inf"), [str(e)]))

        width = max(len(w) for w, _, _, _ in rows)
        print(f"{'word'.ljust(width)}  {'seconds':>7}  {'peak dBFS':>9}")
        failed = 0
        for word, secs, peak_db, problems in rows:
            line = f"{word.ljust(width)}  {secs:7.3f}  {peak_db:9.1f}"
            if problems:
                failed += 1
                line += "  FAIL: " + "; ".join(problems)
            print(line)

        if failed:
            print(f"\n{failed} word(s) failed", file=sys.stderr)
            return 1
        print(f"\n{len(rows)} words ok")
        return 0


if __name__ == "__main__":
    sys.exit(main())
