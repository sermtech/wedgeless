# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "soundfile", "faster-whisper"]
# ///
"""song-prep: suggest a song's tempo and sections so the engineer can fill them in the desk.

READ-ONLY: it never writes to the library. Give it a song folder (song.json + stems/)
or a library folder (songs/*); for each song it prints
  1. the click grid: onsets to the sample, the base interval, a least squares fit of the
     onset times against their integer index (residuals, drift, onsets explained),
  2. the beat against the click: the accent period in clicks (peak level and spectral
     centroid per onset) gives the bpm and the beats per bar,
  3. sections heard on the guide stem (faster-whisper), snapped to the bars of that
     bpm, one "m:ss Label" per line -- the format the desk's "Sections as text" box
     parses,
  4. a "Check by ear" line naming what is uncertain,
  5. at the end of a library run, one summary line per song (--json FILE for the same
     plus the section lines).

Usage:
  uv run -q --script scripts/song-prep.py <song folder or library folder> [--song <id>]
        [--no-guide] [--lang en] [--bpm 120] [--beats 4] [--first <seconds>]
        [--json FILE]

  --no-guide   skip the guide/whisper part (tempo only; much faster)
  --lang       whisper language (default "en")
  --bpm/--beats/--first  override the suggested tempo grid for sections (default: the
               beat measured from the accents, 4 beats per bar, the first accent)
  --json FILE  write the summary and the section lines as JSON

A song with no readable click stem is a clear error and is listed as failed; a song with
no guide stem still gets its tempo. Output is ASCII, to stdout.
"""

import argparse
import json
import math
import re
import sys
from pathlib import Path

# words a guide uses to name a section ("pre chorus" and "prechorus" are one section word)
SECTION_WORDS = {
    "intro": "Intro", "verse": "Verse", "pre chorus": "Pre chorus", "prechorus": "Pre chorus",
    "chorus": "Chorus", "bridge": "Bridge", "interlude": "Interlude", "instrumental": "Instrumental",
    "tag": "Tag", "vamp": "Vamp", "refrain": "Refrain", "outro": "Outro", "ending": "Ending",
    "breakdown": "Breakdown", "turnaround": "Turnaround",
}
NUMBER_WORDS = {"one": 1, "two": 2, "three": 3, "four": 4, "five": 5, "six": 6, "seven": 7,
                "eight": 8, "nine": 9, "ten": 10, "eleven": 11, "twelve": 12, "thirteen": 13,
                "fourteen": 14, "fifteen": 15, "sixteen": 16}
# only these section words carry a number, and only 1 to 4: a guide counts bars out loud
# ("verse one, seventeen"), and those counts are not part of the section's name
NUMBERED = {"verse", "chorus", "bridge", "pre chorus", "interlude", "tag", "vamp"}


def mmss(t):
    """seconds as m:ss, the only time form the desk's "Sections as text" box accepts"""
    s = int(round(t))
    return f"{s // 60}:{s % 60:02d}"


def find_songs(root):
    """the song folders: the root itself, its songs/ folder, or its children"""
    if (root / "song.json").is_file():
        return [root]
    for base in (root / "songs", root):
        if base.is_dir():
            found = sorted(d for d in base.iterdir() if (d / "song.json").is_file())
            if found:
                return found
    return []


def load_song(song_dir):
    with open(song_dir / "song.json", encoding="utf-8") as f:
        return json.load(f)


def stem_path(song_dir, song, role):
    stem = next((s for s in song.get("stems", []) if s.get("role") == role), None)
    if stem is None:
        return None, f'no stem with role "{role}" in song.json'
    path = song_dir / "stems" / stem["file"]
    if not path.is_file():
        return None, f'stem file "{stem["file"]}" (role {role}) is missing on disk'
    return path, None


def stems_of_role(song_dir, song, role):
    """every stem of a role, as (path, file name, error) -- a song can carry more than
    one click (a click, a natural click, an interval click)"""
    found = [s for s in song.get("stems", []) if s.get("role") == role]
    if not found:
        return [], f'no stem with role "{role}" in song.json'
    out = []
    for stem in found:
        path = song_dir / "stems" / stem["file"]
        if not path.is_file():
            out.append((None, stem["file"], 'stem file is missing on disk'))
        else:
            out.append((path, stem["file"], None))
    return out, None


def read_click(path):
    """onset times to the sample, each with its peak level and spectral centroid. The
    coarse onsets come from a 5 ms peak envelope; each is then refined inside its own
    window to the first sample above half of that onset's own peak. Block-wise, so a
    32-channel stem never loads whole; returns (times, levels, centroids, sr)."""
    import numpy as np
    import soundfile as sf

    with sf.SoundFile(str(path)) as f:
        sr = f.samplerate
        hop = max(1, int(round(sr * 0.005)))
        parts = []
        while True:
            block = f.read(hop * 2048, dtype="float32", always_2d=True)  # a multiple of hop
            if block.shape[0] == 0:
                break
            mono = block.mean(axis=1)
            n = (mono.shape[0] // hop) * hop
            parts.append(np.abs(mono[:n]).reshape(-1, hop).max(axis=1))
            if block.shape[0] < hop * 2048:
                break
        env = np.concatenate(parts) if parts else np.zeros(0)
        peak = env.max() if env.size else 0.0
        if peak <= 1e-6:
            return np.zeros(0), np.zeros(0), np.zeros(0), sr
        # onset = a local maximum of the envelope; take them greedily from the loudest down,
        # one per click (a click's tail must not swallow the next click 0.19 s later)
        inner = np.flatnonzero((env[1:-1] >= env[:-2]) & (env[1:-1] > env[2:])) + 1
        cand = [0] if env[0] >= env[1] else []
        cand.extend(int(i) for i in inner if env[i] > 0.05 * peak)
        cand.sort()
        taken, mask = [], np.zeros(env.size, dtype=bool)
        guard = math.ceil(0.1 * sr / hop)
        for j in sorted(cand, key=lambda i: -env[i]):
            if not mask[max(0, j - guard):j + guard + 1].any():
                mask[j] = True
                taken.append(j)
        times, levels, cents = [], [], []
        win = int(round(sr * 0.030))
        for j in sorted(taken):
            a = max(0, (j - 1) * hop)
            f.seek(a)
            mono = f.read((j + 1) * hop - a, dtype="float32", always_2d=True).mean(axis=1)
            if mono.size == 0:
                continue
            amp = np.abs(mono)
            top = float(amp.max())
            above = np.flatnonzero(amp >= 0.5 * top)  # the onset's rising edge
            at = a + (int(above[0]) if above.size else int(np.argmax(amp)))
            times.append(at / sr)
            levels.append(top)
            f.seek(at)
            mono = f.read(win, dtype="float32", always_2d=True).mean(axis=1)
            if mono.size < 16:
                cents.append(0.0)
            else:
                mag = np.abs(np.fft.rfft(mono * np.hanning(mono.size)))
                freq = np.fft.rfftfreq(mono.size, 1.0 / sr)
                cents.append(float((mag * freq).sum() / max(float(mag.sum()), 1e-12)))
    return np.array(times), np.array(levels), np.array(cents), sr


def pulse_interval(times):
    """the click's base interval: the smallest gap value that explains every gap as an
    integer multiple of it within 6 percent (not the median, which a mix of quarters
    and eighths or a long-short click pulls off the grid). Returns (interval, share)."""
    import numpy as np

    gaps = np.diff(times)
    if gaps.size == 0:
        return 0.0, 0.0
    cands = []
    for g in sorted(float(x) for x in gaps):
        if not cands or g - cands[-1] > max(0.004, 0.02 * g):
            cands.append(g)
    cands.append(float(np.median(gaps)))
    best = None
    for c in cands:
        if c < 0.08:  # no click runs faster than 750 bpm
            continue
        k = np.maximum(1.0, np.round(gaps / c))
        err = np.abs(gaps - k * c)
        share = float(np.mean(err <= max(0.010, 0.06 * c)))
        key = (round(share, 3), -float(np.median(err / (k * c))), -c)
        if best is None or key > best[0]:
            best = (key, c, share)
    if best is None:
        return float(np.median(gaps)), 0.0
    return float(best[1]), float(best[2])


def assign_index(times, base):
    """the integer index of each onset on the base interval. A gap that is not a whole
    number of intervals is a hole (a pause, a tempo change): the index still advances by
    the nearest whole number, and a new segment starts there so the fit re-anchors on
    the next onset instead of carrying the error through the rest of the song."""
    import numpy as np

    index = [0]
    seg = [0]
    for i in range(1, len(times)):
        gap = float(times[i]) - float(times[i - 1])
        k = max(1, int(round(gap / base)))
        if abs(gap - k * base) > max(0.012, 0.09 * base):
            seg.append(seg[-1] + 1)
        else:
            seg.append(seg[-1])
        index.append(index[-1] + k)
    return np.array(index), np.array(seg)


def _fit_once(times, index, seg, m, n_seg, fixed=0.0):
    """one least squares pass: t = a[segment] + b * index + s[index % m], alternating
    between the period and the pattern offsets; a fixed period anchors the first pass"""
    import numpy as np

    s = np.zeros(m)
    c = np.zeros(n_seg)
    period = fixed
    for _ in range(4):
        y = times - s[index % m]
        num = den = 0.0
        for g in range(n_seg):
            sel = seg == g
            nn = index[sel].astype(float)
            if nn.size < 2:
                continue
            dev = nn - nn.mean()
            num += float((dev * (y[sel] - y[sel].mean())).sum())
            den += float((dev * dev).sum())
        if den > 0 and fixed <= 0:
            period = num / den
        for g in range(n_seg):
            sel = seg == g
            if sel.any():
                c[g] = float(np.median(times[sel] - s[index[sel] % m] - period * index[sel]))
        resid = times - (c[seg] + period * index + s[index % m])
        for x in range(m):
            sel = (index % m) == x
            if sel.any():
                s[x] += float(np.median(resid[sel]))
        s -= s[0]
    return period, s, c


def fit_grid(times, index, seg, m, fixed=0.0):
    """least squares of the onset times against their index, a long-short click (m = the
    accent period) and a pause (re-anchored per segment) explained instead of bending b.
    A fixed period skips the slope fit, which is how the most common interval is measured
    when the click changes tempo. Returns (period, residuals in ms, pattern offsets)."""
    import numpy as np

    n_seg = int(seg.max()) + 1 if seg.size else 1
    period, s, c = _fit_once(times, index, seg, m, n_seg, fixed=fixed)
    resid = (times - (c[seg] + period * index + s[index % m])) * 1000.0
    return float(period), resid, s


def most_common_period(times, index):
    """the median interval per index step: the click's dominant tempo"""
    import numpy as np

    step = np.maximum(np.diff(index), 1)
    return float(np.median(np.diff(times) / step)) if times.size > 1 else 0.0


def local_period(times, index, offsets, m, sel):
    """the period over part of the song, for the drift"""
    import numpy as np

    nn = index[sel].astype(float)
    if nn.size < 8:
        return 0.0
    y = times[sel] - offsets[index[sel] % m]
    dev = nn - nn.mean()
    den = float((dev * dev).sum())
    return float((dev * (y - y.mean())).sum()) / den if den > 0 else 0.0


def group_stats(values, index, m):
    """one value per position of a period of m clicks: (explained variance, ratio of the
    loudest position to the quietest, that position's number, the means)"""
    import numpy as np

    pos = index % m
    means, within = [], 0.0
    for x in range(m):
        g = values[pos == x]
        if g.size < 3:
            return None
        means.append(float(g.mean()))
        within += float(((g - g.mean()) ** 2).sum())
    total = float(((values - values.mean()) ** 2).sum())
    if total <= 1e-15:
        return None
    hi = int(np.argmax(means))
    lo = int(np.argmin(means))
    ratio = means[hi] / means[lo] if means[lo] > 1e-9 else float("inf")
    return 1.0 - within / total, ratio, hi, means


def accent_pattern(index, level, cen):
    """the period of the accents in clicks: the smallest period whose positions differ
    in peak level (a louder click: 1.15x) or in spectral centroid (a different-sounding
    click: 1.20x). None when every click in the stem is alike."""
    for m in range(2, 9):
        if index.size < 4 * m:
            break
        for name, values, need in (("level", level, 1.15), ("centroid", cen, 1.20)):
            stats = group_stats(values, index, m)
            if stats is None:
                continue
            explained, ratio, hi, means = stats
            if explained >= 0.5 and ratio >= need:
                return (m, name, hi, ratio, means)
    return None


def near_half(bpm):
    """the whole or half number the bpm is within 0.05 of, else None"""
    r = round(bpm * 2) / 2.0
    return r if abs(bpm - r) <= 0.05 else None


def beat_from(click_bpm, accent):
    """the song's beat against the click: (clicks per beat, beats per bar, bpm, note).
    An accent that repeats every 2 clicks is a loud/soft pair (one beat of two eighths),
    so the click does not mark the bar and 4 beats are assumed. A longer accent period
    is the bar: its length is split into beats, preferring 4 per bar, then 3."""
    if accent is None:
        for fac in (1.0, 0.5, 2.0):
            if 60.0 <= click_bpm * fac <= 140.0:
                note = {1.0: "the click itself is the beat",
                        0.5: "the clicks are eighths, so the beat is 2 clicks",
                        2.0: "the click marks every second beat, so a beat is half a click"}[fac]
                return (1.0 / fac, 4, click_bpm * fac, note)
        fac = min((1.0, 0.5, 2.0), key=lambda x: 0.0 if 60.0 <= click_bpm * x <= 140.0
                  else min(abs(click_bpm * x - 60.0), abs(click_bpm * x - 140.0)))
        return (1.0 / fac, 4, click_bpm * fac,
                "no accent either way; the beat is taken as the nearest 60-140 bpm")
    m = accent[0]
    if m == 2:
        return (2.0, 4, click_bpm / 2.0,
                "a loud/soft click pair is one beat, so the bar is 4 beats assumed")
    for beats in (4, 3, 6, 2):
        if m % beats == 0 and 1 <= m // beats <= 4:
            kpb = m // beats
            if 40.0 <= click_bpm / kpb <= 200.0:
                return (float(kpb), beats, click_bpm / kpb,
                        "the accent every %d clicks is the bar" % m)
    return (1.0, m, click_bpm, "the accent every %d clicks is taken as the bar" % m)


def analyse_click(path, name):
    """the grid of one click stem: onsets to the sample, the base interval, the accent
    pattern (level and centroid), the least squares fit with its residuals and drift"""
    import numpy as np

    out = {"file": name, "error": None, "onsets": 0}
    try:
        times, level, cen, sr = read_click(path)
    except Exception as e:
        out["error"] = f"cannot read the stem: {e}"
        return out
    out["sr"] = sr
    out["onsets"] = int(times.size)
    out["first"] = float(times[0]) if times.size else 0.0
    if times.size < 4:
        out["error"] = "fewer than four onsets in the stem"
        return out
    base, share = pulse_interval(times)
    index, seg = assign_index(times, base)
    accent = accent_pattern(index, level, cen)
    m = 1 if accent is None else accent[0]
    period, resid, offsets = fit_grid(times, index, seg, m)
    tempo_note = None
    if period > 0 and float(np.median(np.abs(resid))) > 20.0:
        # one grid does not describe the whole song (a section recorded at another
        # tempo): report the click's most common interval instead of a blend of both
        other, alt, other_offsets = fit_grid(times, index, seg, m, fixed=most_common_period(times, index))
        if other > 0 and float(np.median(np.abs(alt))) < float(np.median(np.abs(resid))):
            period, resid, offsets = other, alt, other_offsets
            tempo_note = "the click changes tempo, so this is its most common interval"
    if period <= 0:
        out["error"] = "the onsets do not fit a grid"
        return out
    click_bpm = 60.0 / period
    kpb, beats, bpm, note = beat_from(click_bpm, accent)
    n_first = index[0]
    n_last = index[-1]
    early = local_period(times, index, offsets, m, index <= n_first + 0.3 * (n_last - n_first))
    late = local_period(times, index, offsets, m, index >= n_last - 0.3 * (n_last - n_first))
    out.update({
        "base": base, "share": share, "accent": accent, "m": m, "period": period,
        "click_bpm": click_bpm, "bpm": bpm, "kpb": kpb, "beats": beats, "note": note,
        "tempo_note": tempo_note,
        "res_med": float(np.median(np.abs(resid))),
        "res_p95": float(np.percentile(np.abs(resid), 95)),
        "explained": int(np.sum(np.abs(resid) <= 10.0)),
        "early_bpm": 60.0 / early if early > 0 else click_bpm,
        "late_bpm": 60.0 / late if late > 0 else click_bpm,
    })
    out["drift"] = out["late_bpm"] - out["early_bpm"]
    # the first downbeat: the first onset on the accent position, else the first click
    first = float(times[0])
    if accent is not None:
        hit = np.flatnonzero((index % m) == accent[2])
        if hit.size:
            first = float(times[hit[0]])
    out["first_downbeat"] = first
    return out


def guide_cues(path, lang, model_box):
    """section words spoken on the guide, each with the time its name starts and the
    number spoken after it (None when the guide does not say one). The audio is
    decoded with soundfile and fed as a 16 kHz mono array: passing a file path would
    send faster-whisper down its PyAV path, which breaks with today's av releases."""
    import faster_whisper
    import numpy as np
    import soundfile as sf

    if model_box[0] is None:
        print("listening to the guide: loading whisper small (cpu, int8) ...", file=sys.stderr)
        model_box[0] = faster_whisper.WhisperModel("small", device="cpu", compute_type="int8")
    model = model_box[0]

    data, sr = sf.read(str(path), dtype="float32", always_2d=True)
    mono = data.mean(axis=1)
    ratio = sr / 16000.0
    if abs(ratio - 1.0) < 1e-6:
        audio = mono
    elif abs(ratio - round(ratio)) < 1e-6:  # e.g. 48 kHz: average each 3 samples
        k = round(ratio)
        audio = mono[: (mono.shape[0] // k) * k].reshape(-1, k).mean(axis=1)
    else:
        audio = np.interp(np.arange(0, mono.shape[0], ratio), np.arange(mono.shape[0]), mono)
    segments, _info = model.transcribe(audio.astype(np.float32), language=lang,
                                       vad_filter=True, word_timestamps=True)

    words = []  # (word, start), punctuation stripped, hyphens split
    for seg in segments:
        for w in seg.words or []:
            tok = re.sub(r"[^a-z0-9' ]", " ", w.word.lower().replace("-", " "))
            for part in tok.split():
                words.append((part, w.start))

    cues = []
    i = 0
    while i < len(words):
        w, t = words[i]
        name = None
        used = 1
        if w == "pre" and i + 1 < len(words) and words[i + 1][0] == "chorus":
            name, used = "pre chorus", 2
        elif w in SECTION_WORDS:
            name = w
        if name is not None:
            num = None
            if i + used < len(words):
                nxt = words[i + used][0]
                if nxt.isdigit():
                    num = int(nxt)
                elif nxt in NUMBER_WORDS:
                    num = NUMBER_WORDS[nxt]
            if num is not None and (name not in NUMBERED or not 1 <= num <= 4):
                num = None  # a count the guide spoke out loud, not part of the name
            cues.append((t, name, num))
            i += used
        else:
            i += 1
    return cues


def section_lines(cues, bpm, beats, t0, t_end):
    """snap each cue to the first bar line at least 0.8 bar after the word starts, and
    print as the desk's box reads: "m:ss Label", with bars appended only when the label
    ends in a number (a trailing number is read as a bar count by the desk)"""
    L = beats * 60.0 / bpm
    kept, dropped = [], []
    for t, name, num in cues:
        n = max(0, math.ceil((t - t0) / L + 0.8 - 1e-9))
        start = t0 + n * L
        if kept and start <= kept[-1][0] + 1e-6:
            dropped.append(SECTION_WORDS[name] + (f" {num}" if num is not None else ""))
        else:
            kept.append((start, name, num))

    lines = []
    for k, (start, name, num) in enumerate(kept):
        label = SECTION_WORDS[name] + (f" {num}" if num is not None else "")
        if label[-1].isdigit():
            nxt = kept[k + 1][0] if k + 1 < len(kept) else t_end
            bars = max(1, math.floor((nxt - start) / L + 1e-9))
            lines.append(f"{mmss(start)} {label} {bars}")
        else:
            lines.append(f"{mmss(start)} {label}")
    return lines, dropped


def process_song(song_dir, args, model_box):
    """print the report for one song; returns (result for the summary, error or None)"""
    res = {"id": song_dir.name, "folder": song_dir.name, "bpm": None, "beats": None,
           "res_med": None, "res_p95": None, "accents": None, "sections": None,
           "check": ""}
    try:
        song = load_song(song_dir)
    except (OSError, ValueError) as e:
        return res, f"cannot read song.json: {e}"
    sid = res["id"] = song.get("id", song_dir.name)
    print(f"== {sid} ==")

    clicks, err = stems_of_role(song_dir, song, "click")
    if err:
        return res, err
    found, skipped = [], []
    for path, name, why in clicks:
        if path is None:
            skipped.append(f"{name}: {why}")
            continue
        info = analyse_click(path, name)
        if info["error"]:
            skipped.append(f'{name}: {info["error"]}')
            continue
        found.append(info)
    for line in skipped:
        print(f"(skipping the click stem {line})")
    if not found:
        return res, "no readable click stem"
    found.sort(key=lambda i: (-round(i["explained"] / max(1, i["onsets"]), 2), -i["onsets"]))
    best = found[0]
    if len(found) > 1:
        others = ", ".join(i["file"] for i in found[1:])
        print(f"Click: {best['file']} of {len(found) + len(skipped)} click stems (others fit worse: "
              f"{others}), {best['onsets']} onsets, first at {best['first']:.2f} s")
    else:
        print(f"Click: {best['file']}, {best['onsets']} onsets, first at {best['first']:.2f} s")

    whole = near_half(best["click_bpm"])
    hint = f"suggest {whole:g}" if whole is not None else "not a whole or half number"
    print(f"Click grid: {best['click_bpm']:.2f} bpm ({hint}); residual median {best['res_med']:.1f} ms, "
          f"p95 {best['res_p95']:.1f} ms; {best['explained']} of {best['onsets']} onsets explained")
    print(f"Drift: {best['early_bpm']:.2f} -> {best['late_bpm']:.2f} bpm (first and last 30 percent)")
    if best["accent"] is None:
        print("Accents: none (every click in this stem is alike in level and brightness)")
    else:
        m, kind, hi, means = best["accent"][0], best["accent"][1], best["accent"][2], best["accent"][4]
        lo = min(means)
        unit = " Hz" if kind == "centroid" else ""
        places = 0 if kind == "centroid" else 2
        print(f"Accents: yes, every {m} click{'s' if m > 1 else ''} ({kind} "
              f"{means[hi]:.{places}f}{unit} at the accent vs {lo:.{places}f}{unit} elsewhere, "
              f"position {hi} of {m})")
    bpm = best["bpm"]
    whole = near_half(bpm)
    hint = f"suggest {whole:g}" if whole is not None else "not a whole or half number"
    kpb = best["kpb"]
    kpb_text = f"{kpb:g} click{'s' if kpb != 1 else ''} per beat"
    print(f"Beat: {bpm:.2f} bpm ({hint}), {kpb_text}, {best['beats']} beats per bar: {best['note']}")
    cands = (0.5 * bpm, bpm, 2.0 * bpm)
    click_note = "" if any(abs(best["click_bpm"] - c) < 0.01 for c in cands) \
        else f" (the click itself is {best['click_bpm']:.2f})"
    print(f"Tempo candidates: x0.5 = {cands[0]:.2f}, x1 = {cands[1]:.2f}, x2 = {cands[2]:.2f}{click_note}")

    res.update({"bpm": round(bpm, 2), "beats": best["beats"], "res_med": round(best["res_med"], 2),
                "res_p95": round(best["res_p95"], 2), "grid_bpm": round(best["click_bpm"], 2),
                "drift_bpm": round(best["drift"], 3), "onsets": best["onsets"],
                "onsets_explained": best["explained"], "click_stem": best["file"],
                "first_downbeat": round(best["first_downbeat"], 3),
                "accents": f"yes ({best['m']})" if best["accent"] is not None else "no"})

    notes = []
    if best["tempo_note"]:
        notes.append(best["tempo_note"])
    notes.append(best["note"])
    if best["explained"] < best["onsets"]:
        notes.append(f"{best['onsets'] - best['explained']} onsets miss the grid")
    if best["res_p95"] > 15.0:
        notes.append(f"the grid has wide residuals (p95 {best['res_p95']:.0f} ms)")
    if best["share"] < 0.9 and best["m"] > 1:
        notes.append(f"the click alternates long and short ({best['share'] * 100:.0f} percent of the "
                     "gaps are one base interval)")
    elif best["share"] < 0.9:
        notes.append(f"only {best['share'] * 100:.0f} percent of the gaps fit one interval")
    if abs(best["drift"]) >= 0.1:
        notes.append(f"the grid drifts {best['drift']:+.2f} bpm over the song")
    if near_half(bpm) is None:
        notes.append(f"{bpm:.2f} bpm is not a whole or half number")

    if args.no_guide:
        notes.append("no guide: tempo only")
        print("Check by ear before you save: " + "; ".join(notes) + ".")
        res["check"] = "; ".join(notes[:3])
        return res, None

    guide, err = stem_path(song_dir, song, "guide")
    if err:
        notes.append("no guide: tempo only")
        print()
        print(f"Sections: {err} -- tempo only")
        print("Check by ear before you save: " + "; ".join(notes) + ".")
        res["check"] = "; ".join(notes[:3])
        return res, None
    print(f"listening to the guide of {sid} ({args.lang}) ...", file=sys.stderr)
    try:
        cues = guide_cues(guide, args.lang, model_box)
    except Exception as e:
        notes.append(f'cannot read the guide stem: {e}')
        print()
        print(f"Sections: cannot read the guide stem ({e}) -- tempo only")
        print("Check by ear before you save: " + "; ".join(notes) + ".")
        res["check"] = "; ".join(notes[:3])
        return res, None

    bpm = args.bpm if args.bpm else (whole if whole is not None else bpm)
    beats = args.beats if args.beats else best["beats"]
    t0 = args.first if args.first is not None else best["first_downbeat"]
    t_end = song["length_samples"] / best["sr"] if song.get("length_samples") else 0.0
    lines, dropped = section_lines(cues, bpm, beats, t0, t_end)
    res["beats"] = beats
    res["sections"] = lines

    print()
    print("Sections (one entry per line for the desk's \"Sections as text\" box):")
    if lines:
        for line in lines:
            print(line)
    else:
        print("(none heard)")

    if args.bpm:
        notes.append(f"the tempo was given on the command line ({bpm:.2f} bpm, {beats} beats per bar)")
    if args.first is not None:
        notes.append(f"the first downbeat was given on the command line ({args.first:.2f} s)")
    else:
        notes.append(f"the first downbeat is the first accent ({t0:.2f} s)" if best["accent"]
                     else f"the first downbeat is the first click ({t0:.2f} s)")
    notes.append("labels and numbers come from speech recognition of the guide")
    if dropped:
        notes.append(f"{len(dropped)} cue(s) landed on the bar line of the section before and were "
                     f"dropped: {', '.join(dropped)}")
    if not lines:
        notes.append("no section words were heard, so there is nothing to paste")
    print("Check by ear before you save: " + "; ".join(notes) + ".")
    res["check"] = "; ".join(notes[:3])
    return res, None


def print_summary(results):
    """one line per song: id, suggested bpm, beats, residual, accents, sections, what to check"""
    print()
    print("Summary (one line per song):")
    print(f"{'song':<46} {'bpm':>7} {'beats':>5} {'med/p95 ms':>13} {'accents':>8} "
          f"{'sections':>8}  check")
    for r in results:
        bpm = f"{r['bpm']:.2f}" if r.get("bpm") else "-"
        if r.get("res_med") is None:
            resid = "-"
        else:
            resid = f"{r['res_med']:.1f}/{r['res_p95']:.1f}"
        sections = "-" if r.get("sections") is None else str(len(r["sections"]))
        print(f"{r['id']:<46} {bpm:>7} {str(r.get('beats') or '-'):>5} {resid:>13} "
              f"{str(r.get('accents') or '-'):>8} {sections:>8}  {r.get('check') or '-'}")


def main():
    ap = argparse.ArgumentParser(description="Suggest tempo and sections for Wedgeless songs (read-only).")
    ap.add_argument("path", help="a song folder (song.json + stems/) or a library folder (songs/)")
    ap.add_argument("--song", help="only this song id (or folder name) in a library")
    ap.add_argument("--no-guide", action="store_true", help="skip the guide/whisper part")
    ap.add_argument("--lang", default="en", help="guide language for whisper (default: en)")
    ap.add_argument("--bpm", type=float, help="tempo for the section bar lines (default: the accented beat)")
    ap.add_argument("--beats", type=int, help="beats per bar (default: from the accents)")
    ap.add_argument("--first", type=float, help="seconds of the first downbeat (default: the first accent)")
    ap.add_argument("--json", help="also write the summary and the section lines as JSON to this file")
    args = ap.parse_args()

    root = Path(args.path)
    songs = find_songs(root)
    is_library = not (root / "song.json").is_file()
    if args.song:
        songs = [d for d in songs if d.name == args.song
                 or (load_song(d).get("id") == args.song if (d / "song.json").is_file() else False)]
    if not songs:
        print(f"ERROR: no song folders with a song.json under {root}", file=sys.stderr)
        return 1

    sys.stdout.reconfigure(encoding="ascii", errors="backslashreplace")
    model_box = [None]  # the whisper model, loaded once and reused
    failed = 0
    results = []
    for i, song_dir in enumerate(songs):
        if i:
            print()
        res, err = process_song(song_dir, args, model_box)
        results.append(res)
        if err:
            failed += 1
            print(f"ERROR ({song_dir.name}): {err}")
            res["check"] = "ERROR: " + err
    if is_library or len(results) > 1:
        print_summary(results)
    if args.json:
        with open(args.json, "w", encoding="utf-8") as f:
            json.dump({"songs": results}, f, indent=2)
        print(f"\nwrote {args.json}", file=sys.stderr)
    if failed:
        print(f"\n{failed} of {len(songs)} song(s) failed.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
