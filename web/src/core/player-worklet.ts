// AudioWorklet wrapper around the jitter buffer (thin: the logic and its tests are in jitter.ts).
// Loaded by audio-output.ts through Vite's `?worker&url`.

import { JitterBuffer, SAMPLE_RATE, type JitterPacket, type JitterStats } from "./jitter";
import type { BufferMode } from "./protocol";

declare class AudioWorkletProcessor {
  readonly port: MessagePort;
  constructor(options?: unknown);
}
declare function registerProcessor(name: string, ctor: new (options?: unknown) => AudioWorkletProcessor): void;
declare const currentFrame: number;

export type WorkletIn =
  | ({ t: "packet" } & JitterPacket)
  | { t: "mode"; mode: BufferMode }
  | { t: "ramp"; fromDb: number; ms: number }
  | { t: "reset" };
export type WorkletOut = { t: "stats"; stats: JitterStats };

class WedgelessPlayer extends AudioWorkletProcessor {
  private readonly buf = new JitterBuffer("balanced");
  private nextStatsFrame = 0;

  constructor() {
    super();
    this.port.onmessage = (ev: MessageEvent<WorkletIn>) => {
      const m = ev.data;
      if (m.t === "packet") this.buf.push(m);
      else if (m.t === "mode") this.buf.setMode(m.mode);
      else if (m.t === "ramp") this.buf.setRamp(m.fromDb, m.ms);
      else this.buf.reset();
    };
  }

  process(_inputs: Float32Array[][], outputs: Float32Array[][]): boolean {
    const out = outputs[0];
    const l = out[0];
    const r = out[1] ?? out[0];
    this.buf.pull(l, r, l.length);
    if (currentFrame >= this.nextStatsFrame) {
      this.nextStatsFrame = currentFrame + SAMPLE_RATE;
      const msg: WorkletOut = { t: "stats", stats: this.buf.stats() };
      this.port.postMessage(msg);
    }
    return true;
  }
}

registerProcessor("wedgeless-player", WedgelessPlayer);
