// A tiny 48 kHz mono 16-bit WAV writer and the generated test song (4 stems, 20 bars at 240 bpm = 20 s).
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const RATE = 48000;

export function wav(samples: Float32Array): Buffer {
  const data = Buffer.alloc(samples.length * 2);
  samples.forEach((s, i) => data.writeInt16LE(Math.round(Math.max(-1, Math.min(1, s)) * 32767), i * 2));
  const head = Buffer.alloc(44);
  head.write("RIFF", 0);
  head.writeUInt32LE(36 + data.length, 4);
  head.write("WAVEfmt ", 8);
  head.writeUInt32LE(16, 16);
  head.writeUInt16LE(1, 20); // PCM
  head.writeUInt16LE(1, 22); // mono
  head.writeUInt32LE(RATE, 24);
  head.writeUInt32LE(RATE * 2, 28);
  head.writeUInt16LE(2, 32);
  head.writeUInt16LE(16, 34);
  head.write("data", 36);
  head.writeUInt32LE(data.length, 40);
  return Buffer.concat([head, data]);
}

/** `seconds` of a sine at `hz`, amplitude `gain` */
export function sine(hz: number, seconds: number, gain = 0.3): Float32Array {
  const n = RATE * seconds;
  const a = new Float32Array(n);
  for (let i = 0; i < n; i++) a[i] = gain * Math.sin((2 * Math.PI * hz * i) / RATE);
  return a;
}

/** the four stems of a song `seconds` long at `bpm`, with a click on every beat: what an import needs to be accepted */
function songFolder(dir: string, name: string, seconds: number, bpm: number): string {
  const folder = join(dir, name);
  mkdirSync(folder, { recursive: true });
  const beat = (RATE * 60) / bpm;
  const n = RATE * seconds;
  const stem = (f: (i: number) => number) => {
    const a = new Float32Array(n);
    for (let i = 0; i < n; i++) a[i] = f(i);
    return a;
  };
  const tone = (hz: number, i: number) => Math.sin((2 * Math.PI * hz * i) / RATE);
  writeFileSync(join(folder, "Click.wav"), wav(stem((i) => (i % beat < RATE * 0.01 ? 0.3 * tone(1000, i) : 0))));
  writeFileSync(join(folder, "Guide.wav"), wav(stem((i) => (Math.floor(i / RATE) % 2 === 0 ? 0.15 * tone(440, i) : 0))));
  writeFileSync(join(folder, "Drums.wav"), wav(stem((i) => (i % (beat / 2) < RATE * 0.1 ? 0.3 * (Math.random() * 2 - 1) * (1 - (i % (beat / 2)) / (RATE * 0.1)) : 0))));
  writeFileSync(join(folder, "Bass.wav"), wav(sine(55, seconds)));
  return folder.replace(/\\/g, "/");
}

/** an 8 s song at the 120 bpm the importer reads it at: 4 bars, for the player stories that must not wait */
export function makeShortSongFolder(dir: string, name = "Wedgeless Short 120bpm"): string {
  return songFolder(dir, name, 8, 120);
}

/** writes <dir>/Wedgeless Test 240bpm/{Click,Guide,Drums,Bass}.wav and returns the folder path (forward slashes) */
export function makeSongFolder(dir: string): string {
  const folder = join(dir, "Wedgeless Test 240bpm");
  mkdirSync(folder, { recursive: true });
  const n = RATE * 20;
  const beat = RATE / 4; // 240 bpm
  const stem = (f: (i: number) => number) => {
    const a = new Float32Array(n);
    for (let i = 0; i < n; i++) a[i] = f(i);
    return a;
  };
  const tone = (hz: number, i: number) => Math.sin((2 * Math.PI * hz * i) / RATE);
  writeFileSync(join(folder, "Click.wav"), wav(stem((i) => (i % beat < 480 ? 0.3 * tone(1000, i) : 0))));
  writeFileSync(join(folder, "Guide.wav"), wav(stem((i) => (Math.floor(i / RATE) % 2 === 0 ? 0.15 * tone(440, i) : 0))));
  writeFileSync(join(folder, "Drums.wav"), wav(stem((i) => (i % beat < 4800 ? 0.3 * (Math.random() * 2 - 1) * (1 - (i % beat) / 4800) : 0))));
  writeFileSync(join(folder, "Bass.wav"), wav(stem((i) => 0.3 * tone(55, i))));
  return folder.replace(/\\/g, "/");
}
