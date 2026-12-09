# How-to recipes

Short recipes for the jobs you do every week. Build and install steps: [BUILDING.md](BUILDING.md).

- [1. First run](#1-first-run)
- [2. Set up the phones](#2-set-up-the-phones)
- [3. Import a multitrack song](#3-import-a-multitrack-song)
- [4. Mark the sections](#4-mark-the-sections)
- [5. Build a setlist and play it](#5-build-a-setlist-and-play-it)
- [6. Send the stems to the house](#6-send-the-stems-to-the-house)
- [7. Pads and spoken cues (experimental)](#7-pads-and-spoken-cues-experimental)

## 1. First run

1. Start `wedgeless` (see BUILDING.md). It prints a band password on its console.
2. Open http://localhost:8842/desk on the PC. On **Inputs**, pick your audio interface and name the channels.
3. On **Musicians**, add one card per musician. Mark the worship leader as **Leader**.

## 2. Set up the phones

1. Phones join the stage WiFi (a 5 GHz network used only by the stage; see the README).
2. Use **Brave** and turn on background play (Brave settings, under Media). The sound then keeps playing with the screen off.
3. Scan the QR code on the desk's **Musicians** page, pick your name, type the band password, press **Start listening**.
4. Use wired earbuds. The sound starts quiet and rises on its own.

## 3. Import a multitrack song

**Files:** one WAV or AIFF file per instrument (stems), all from the same song, in one folder or one ZIP. Any sample rate:
Wedgeless converts a copy to 48 kHz once and never changes your files. Stems you rent inside another app cannot be imported.

**Names do the work.** The file names set each stem's role; the folder name can carry the tempo and key:

```
Music/
  Gentle Hill 72bpm Key of G/
    Click.wav        ears only, never the house
    Guide.wav        ears only ("Cues" works too)
    Drums.wav
    Bass.wav
    Keys.wav
    EG.wav           electric guitar ("AG" for acoustic)
    BGV.wav          backing vocals
    Pad.wav
```

**Where:** anywhere inside your **Music** folder, or inside a folder you add on the **Library** page under
**Folders you can import from** (for example `D:/Multitracks`).

**Import:** **Library** > **Choose a folder** > pick the song > **Import**. Check the roles (a stem it could not name is
marked **Other** and kept out of the house), type the tempo if the names had none, then save. **Import all** brings in
every song in those folders. Importing the same folder again updates that song.

## 4. Mark the sections

Open the song in **Library**. In **Sections as text**, type the bar counts in order, or times for a free part:

```
Intro 4, Verse 1 8, Chorus 8, Verse 2 8, Chorus 8, Bridge 8, Chorus 8, Outro 4
0:41 Chorus, 1:35 Outro
```

The sections appear on the waveform. **Tap tempo** helps when the tempo is not known. Sections are what the leader jumps to.

## 5. Build a setlist and play it

1. **Playback** > **Plan** > **New setlist**. **Add song** and type part of a title. Drag rows to reorder, then save.
2. Choose how each song ends: wait for Play, or go on to the next song (crossfade or overlap).
3. Play from the desk, or from the leader's phone (its **Leader** tab): Play with a count-in, jump to a section, repeat it,
   go on, stop at the end of the bar. Click and guide stay in the ears.

## 6. Send the stems to the house

On **Routing**, send each stem group (Drums, Percussion, Bass, Keys, Guitars, Backing vocals, Pads and FX, Other) to an
output of your interface, and patch those outputs to channels on your desk. Click and guide never reach the house.

## 7. Pads and spoken cues (experimental)

- **Pads:** a folder `<library>/pads/<name>/` with one WAV per key, named `C Db D Eb E F Gb G Ab A Bb B` (48 kHz, 6 to 120 s).
  The pad follows the song's key. `scripts/make-pads.py` renders a set.
- **Spoken cues:** a folder `<library>/cues/<pack>/` with short WAV words (48 kHz mono, at most 2 s): `intro`, `verse`,
  `chorus`, `bridge` and the like, `1` to `8` for counts. `scripts/make-cues.py` renders a pack with the Windows voices.
