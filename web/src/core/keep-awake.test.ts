// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AudioOutput } from "./audio-output";
import { fakeNet, MemoryStorage } from "./fake-socket";
import { createWsPlayer } from "./player";
import { WsClient } from "./ws-client";

afterEach(() => vi.restoreAllMocks());

function makePlayer(wakeLock: unknown) {
  const client = new WsClient({ app: "phone", version: "0", ua: "t", storage: new MemoryStorage(), socket: fakeNet().factory });
  const output = { unlock() {}, start: async () => {}, stop() {}, push() {}, setMode() {}, reset() {}, outputLatencyMs: () => null, pipelineLatencyMs: () => 0, path: () => "basic", onStats: () => () => {} };
  return createWsPlayer({ client, createOutput: () => output as unknown as AudioOutput, wakeLock: wakeLock as never });
}

describe("keep awake without the Wake Lock API", () => {
  it("unlock() inside the tap plays a muted, looping, inline video; stop() ends it", () => {
    const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
    const pause = vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
    const player = makePlayer(null);
    player.unlock();
    expect(play).toHaveBeenCalledTimes(1);
    const video = play.mock.contexts[0] as HTMLVideoElement;
    expect(video.muted).toBe(true);
    expect(video.loop).toBe(true);
    expect(video.hasAttribute("playsinline")).toBe(true);
    player.unlock();
    expect(play).toHaveBeenCalledTimes(1);
    player.stop();
    expect(pause).toHaveBeenCalledTimes(1);
  });

  it("no video when the browser has the wake lock", () => {
    const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
    makePlayer({ request: async () => ({ release: async () => {} }) }).unlock();
    expect(play).not.toHaveBeenCalled();
  });
});
