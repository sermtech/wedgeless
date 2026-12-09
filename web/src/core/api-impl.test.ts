import { describe, expect, it, vi } from "vitest";
import { createWsDeskApi, createWsLeaderApi, createWsMixApi } from "./api-impl";
import { createCore } from "./core";
import { fakeNet, MemoryStorage, type FakeSocket } from "./fake-socket";
import { isClientMsg } from "./guards";
import { ProtocolError, RequestTimeoutError, WsClient } from "./ws-client";

async function online() {
  const net = fakeNet();
  const client = new WsClient({ app: "phone", version: "0", ua: "t", storage: new MemoryStorage(), socket: net.factory });
  const p = client.connect("https://pc:8843");
  const sock = net.last();
  sock.open();
  sock.receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null });
  await p;
  return { client, sock };
}
/** answers every command with the given result fields */
function autoOk(sock: FakeSocket, result: (m: Record<string, unknown>) => object = () => ({})) {
  const send = sock.send.bind(sock);
  sock.send = (d: string) => {
    send(d);
    const m = JSON.parse(d);
    if (m.id !== undefined && m.type !== "hello") queueMicrotask(() => sock.receive({ v: 1, type: "ok", re: m.id, ...result(m) }));
  };
}

describe("MixApi over the ws client", () => {
  it("resolves dB setters to the value the engine applied, not the requested one", async () => {
    const { client, sock } = await online();
    autoOk(sock, (m) => (m.type === "set_send" ? { applied_db: 10 } : { applied_db: -2.5 }));
    const mix = createWsMixApi(client);
    expect(await mix.setSend("in:3", 14)).toBe(10);
    expect(await mix.setMaster(0)).toBe(-2.5);
  });

  it("resolves set_pan to the position the engine applied and rejects when the reply has none", async () => {
    const { client, sock } = await online();
    autoOk(sock, () => ({ applied_pos: 0.75 }));
    const mix = createWsMixApi(client);
    expect(await mix.setPan("in:3", 3)).toBe(0.75);
    expect(await createWsDeskApi(client).setMixPan("ana", "in:3", 3)).toBe(0.75);
    const bare = await online();
    autoOk(bare.sock);
    await expect(createWsMixApi(bare.client).setPan("in:3", 0)).rejects.toBeInstanceOf(ProtocolError);
  });

  it("Engineer's mix sends reset_mix with no fields", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    await createWsMixApi(client).resetMix();
    expect(sock.last("reset_mix")).toMatchObject({ v: 1, type: "reset_mix" });
  });

  it("rejects when the reply carries no applied value", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    await expect(createWsMixApi(client).setSend("in:3", 0)).rejects.toBeInstanceOf(ProtocolError);
  });

  it("onMix fires when the mix changes and not for other state changes", async () => {
    const { client, sock } = await online();
    const mix = createWsMixApi(client);
    const seen: number[] = [];
    mix.onMix((m) => seen.push(m.master_db as number));
    const base = { transport: { state: "stopped" }, setlist: { id: null, index: null, items: [] }, ears_faded: false, stage_locked: false, device: { ok: true, reason: null } };
    sock.receive({ v: 1, type: "state", ...base, mix: { sends: {}, me: [], master_db: 0, tone: "natural", ceiling_db: -6, buffer: "balanced" } });
    sock.receive({ v: 1, type: "delta", seq: 1, changes: [{ path: ["stage_locked"], value: true }] });
    sock.receive({ v: 1, type: "delta", seq: 2, changes: [{ path: ["mix", "master_db"], value: -4 }] });
    expect(seen).toEqual([0, -4]);
    expect(mix.getMix().master_db).toBe(-4);
  });
});

describe("DeskApi over the ws client", () => {
  it("sends the tone, the default-mix save and the effect send with the contract's field names", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    const desk = createWsDeskApi(client);
    await desk.setMixTone("ana", "warmer");
    await desk.setMixDefault("ana");
    await desk.setFxSend(3, "reverb", null);
    expect(sock.last("mix.set_tone")).toMatchObject({ musician_id: "ana", tone: "warmer" });
    expect(sock.last("mix.set_default")).toMatchObject({ musician_id: "ana" });
    expect(sock.last("strip.set_fx_send")).toMatchObject({ input: 3, fx: "reverb", db: null });
  });

  it("returns the new musician id and the imported song with its warnings", async () => {
    const { client, sock } = await online();
    autoOk(sock, (m) => (m.type === "musician.add" ? { musician_id: "gus" } : { song: { id: "s" }, warnings: ["w1"] }));
    const desk = createWsDeskApi(client);
    expect(await desk.addMusician("Gus")).toEqual({ musician_id: "gus" });
    expect(await desk.importSong("C:/x")).toEqual({ song: { id: "s" }, warnings: ["w1"] });
  });
});

describe("seek and the song's waveform", () => {
  it("sends transport.seek with the position in samples and reads the peaks of song.waveform", async () => {
    const { client, sock } = await online();
    autoOk(sock, (m) => (m.type === "song.waveform" ? { waveform: { length_samples: 8400000, bins: 3, peaks: [0, 128, 255] } } : {}));
    const leader = createWsLeaderApi(client);
    await leader.seek!(4200000);
    expect(sock.last("transport.seek")).toMatchObject({ position: 4200000 });
    expect(await leader.waveform!("gentle-hill")).toEqual({ length_samples: 8400000, bins: 3, peaks: [0, 128, 255] });
  });

  it("rejects a song.waveform reply that carries no waveform", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    await expect(createWsLeaderApi(client).waveform!("gentle-hill")).rejects.toBeInstanceOf(ProtocolError);
  });
});

/** online, and the socket answers nothing: only a request timeout can end the wait */
async function silent() {
  const net = fakeNet();
  const client = new WsClient({ app: "phone", version: "0", ua: "t", storage: new MemoryStorage(), socket: net.factory, pingMs: 3_600_000, deadAfterMs: 3_600_000 });
  const up = client.connect("https://pc:8843");
  net.last().open();
  net.last().receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null });
  await up;
  return client;
}

describe("a big song's first waveform", () => {
  it("waits up to 10 minutes for song.waveform, like song.import, and gives up after that", async () => {
    vi.useFakeTimers();
    try {
      // the engine works the peaks out of the stems on the first request: minutes for a long song
      const asking = createWsLeaderApi(await silent()).waveform!("gentle-hill");
      const outcome = asking.then(() => "ok", (e: unknown) => e);
      await vi.advanceTimersByTimeAsync(9 * 60 * 1000);
      let settled = false;
      void outcome.then(() => { settled = true; });
      await vi.advanceTimersByTimeAsync(0);
      expect(settled).toBe(false);
      await vi.advanceTimersByTimeAsync(61 * 1000);
      expect(await outcome).toBeInstanceOf(RequestTimeoutError);
    } finally { vi.useRealTimers(); }
  });
});

describe("a big song.save", () => {
  it("waits up to 10 minutes for the reply, like song.import, and gives up after that", async () => {
    vi.useFakeTimers();
    try {
      // no reply is ever sent; the socket is kept alive so only the request timeout can end the wait
      const net = fakeNet();
      const client = new WsClient({ app: "phone", version: "0", ua: "t", storage: new MemoryStorage(), socket: net.factory, pingMs: 3_600_000, deadAfterMs: 3_600_000 });
      const up = client.connect("https://pc:8843");
      net.last().open();
      net.last().receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null });
      await up;
      const saving = createWsDeskApi(client).saveSong({ id: "s" } as never);
      const outcome = saving.then(() => "ok", (e: unknown) => e);
      await vi.advanceTimersByTimeAsync(9 * 60 * 1000);
      let settled = false;
      void outcome.then(() => { settled = true; });
      await vi.advanceTimersByTimeAsync(0);
      expect(settled).toBe(false);
      await vi.advanceTimersByTimeAsync(61 * 1000);
      expect(await outcome).toBeInstanceOf(RequestTimeoutError);
    } finally { vi.useRealTimers(); }
  });
});

describe("every message the APIs send is a valid contract message (guards.ts)", () => {
  it("passes isClientMsg", async () => {
    const { client, sock } = await online();
    autoOk(sock, () => ({ applied_db: 0, applied_pos: 0, musician_id: "x", song: {}, warnings: [], setlist: {}, waveform: { length_samples: 0, bins: 0, peaks: [] } }));
    const mix = createWsMixApi(client), leader = createWsLeaderApi(client), desk = createWsDeskApi(client);
    await Promise.all([
      mix.setSend("in:1", -3), mix.setMute("in:1", true), mix.setMe(["in:1"]), mix.setPan("in:1", 0.5), mix.setMaster(null),
      mix.moreMe(1), mix.setTone("warmer"), mix.resetMix(),
      leader.play(), leader.play("verse-1"), leader.cue("s"), leader.cue("s", "intro"), leader.stop("bar"), leader.jump("chorus-2", "bar"),
      leader.loop("bridge", true), leader.vamp(false), leader.selectSetlistItem("l", 1), leader.selectSetlistItemById("l", "i2"),
      leader.nextItem(), leader.prevItem(), leader.cancelQueued(3), leader.repeat("once"), leader.repeat("keep", "bridge"),
      leader.repeat("off"), leader.unfade(), leader.stop("fade", 6000),
      leader.setGroupLevel("drums", null), leader.setGroupMute("drums", true), leader.seek!(240000), leader.waveform!("s"),
      desk.setMixSend("ana", "in:1", 0), desk.setMixMute("ana", "in:1", false), desk.setMixPan("ana", "in:1", -1), desk.setMixMaster("ana", -3),
      desk.setMixMe("ana", []), desk.setMixTone("ana", "brighter"), desk.setMixDefault("ana"), desk.setFxSend(1, "delay", 3), desk.setStrip(1, "eq", "b1_gain_db", 2), desk.setStripActivity(1, "gate", false), desk.setFx("reverb", "size", 0.4),
      desk.setRouting({} as never), desk.confirmRouting("c-1"), desk.setSafety({}), desk.setSafety({ musicianId: "ana", ceilingDb: -9, safeStartDb: -20, fadeInMs: 4000 }),
      desk.setHouseDelay(8), desk.fadeAllEars(), desk.unfadeAllEars(), desk.setSolo("in:1", null, true), desk.setStageLock(true),
      desk.addMusician("Gus", "leader"), desk.renameMusician("ana", "A"), desk.removeMusician("ana"), desk.setMusicianRole("ana", "musician"),
      desk.releaseMusician("ana"), desk.setPins({ leaderPin: "123456" }), desk.selectDevice({} as never), desk.importSong("x"),
      desk.saveSong({} as never), desk.saveSetlist({} as never), desk.deleteSetlist("l"), desk.setLibraryPath("x"), desk.setLibraryGroups([{ id: "a", name: "A" }]),
      desk.setMidi({ inPort: null, outPort: "p", map: {} as never }), desk.setMidiLearn(true), desk.setPlayerFade(6000),
      desk.setGroupMute("keys", false),
    ]);
    const sent = sock.msgs().filter((m) => m.type !== "hello");
    expect(sent.length).toBeGreaterThan(50);
    for (const m of sent) expect(isClientMsg(m), JSON.stringify(m)).toBe(true);
  });
});

describe("the player phases (CORE-API 11, 2026-11-30)", () => {
  it("sends the queue, repeat, unfade, fade length, group mute and MIDI learn messages the leader and the desk have", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    const leader = createWsLeaderApi(client), desk = createWsDeskApi(client);
    await leader.cancelQueued(4);
    expect(sock.last("transport.cancel")).toMatchObject({ v: 1, queue_id: 4 });
    await leader.repeat("keep", "chorus-1");
    expect(sock.last("transport.repeat")).toMatchObject({ mode: "keep", section_id: "chorus-1" });
    await leader.repeat("off");
    expect(sock.last("transport.repeat")).toMatchObject({ mode: "off" });
    expect(isClientMsg(sock.last("transport.repeat"))).toBe(true);
    await leader.unfade();
    expect(sock.last("transport.unfade")).toMatchObject({ v: 1, type: "transport.unfade" });
    await leader.stop("fade", 4500);
    expect(sock.last("transport.stop")).toMatchObject({ when: "fade", fade_ms: 4500 });
    await leader.jump("chorus-1", "section_end");
    expect(sock.last("transport.jump")).toMatchObject({ section_id: "chorus-1", at: "section_end" });
    await leader.selectSetlistItemById("2026-11-29", "i3");
    expect(sock.last("setlist.select")).toMatchObject({ setlist_id: "2026-11-29", item_id: "i3" });
    expect(sock.last("setlist.select").index).toBeUndefined();
    await leader.setGroupMute("drums", true);
    expect(sock.last("tracks.set_group_mute")).toMatchObject({ group: "drums", on: true });
    await desk.setGroupMute("keys", false);
    expect(sock.last("tracks.set_group_mute")).toMatchObject({ group: "keys", on: false });
    await desk.setPlayerFade(6000);
    expect(sock.last("settings.set")).toMatchObject({ player: { fade_ms: 6000 } });
    await desk.setMidiLearn(true);
    expect(sock.last("midi.learn")).toMatchObject({ on: true });
  });

  it("saveSetlist resolves with the list the engine saved, ids and all", async () => {
    const { client, sock } = await online();
    autoOk(sock, () => ({ setlist: { schema: 1, id: "l", name: "L", items: [{ id: "i1", song_id: "s" }] } }));
    const saved = await createWsDeskApi(client).saveSetlist({ schema: 1, id: "l", name: "L", items: [] });
    expect(saved.items.map((it) => it.id)).toEqual(["i1"]);
  });

  it("a setlist.save reply without the saved list is a ProtocolError", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    await expect(createWsDeskApi(client).saveSetlist({ schema: 1, id: "l", name: "L", items: [] })).rejects.toBeInstanceOf(ProtocolError);
  });

  it("onMidiInput hears the midi.input push while MIDI learn runs", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    const heard: unknown[] = [];
    createWsDeskApi(client).onMidiInput((m) => heard.push(m));
    // the amended shape (CORE-API 11, 2026-11-30 player phase 2): the message sits under `input`
    sock.receive({ v: 1, type: "midi.input", input: { type: "note_on", channel: 16, number: 60, value: 100 } });
    sock.receive({ v: 1, type: "meters", inputs: {}, groups: {}, mixes: {}, limiter_gr: {} });
    expect(heard).toEqual([{ type: "note_on", channel: 16, number: 60, value: 100 }]);
  });
});

describe("messages to phones (CORE-API 11, 2026-11-27 wave 3)", () => {
  it("sendMessage sends message.send and resolves with the message id and the phones it went to", async () => {
    const { client, sock } = await online();
    autoOk(sock, () => ({ message_id: "m-1", to: ["ana"] }));
    const leader = createWsLeaderApi(client);
    expect(await leader.sendMessage("ana", "Chorus again")).toEqual({ message_id: "m-1", to: ["ana"] });
    expect(sock.last("message.send")).toMatchObject({ v: 1, to: "ana", text: "Chorus again" });
    expect(isClientMsg(sock.last("message.send"))).toBe(true);
    await leader.sendMessage(null, "Watch me");
    expect(sock.last("message.send")).toMatchObject({ to: null, text: "Watch me" });
  });

  it("a reply without a message id and a target list is a ProtocolError", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    await expect(createWsLeaderApi(client).sendMessage(null, "Watch me")).rejects.toBeInstanceOf(ProtocolError);
  });

  it("messageSeen sends message.seen, and the message and message_seen pushes reach the core's subscriptions", async () => {
    const net = fakeNet();
    const core = createCore({ mock: false, app: "phone", client: { socket: net.factory, storage: new MemoryStorage() } });
    const up = core.open("https://pc:8843");
    const sock = net.last();
    sock.open();
    sock.receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null });
    await up;
    const got: unknown[] = [];
    const seen: unknown[] = [];
    core.onMessage((m) => got.push(m));
    core.onMessageSeen((m) => seen.push(m));
    sock.receive({ v: 1, type: "message", message_id: "m-1", from: "Engineer", text: "Chorus again" });
    sock.receive({ v: 1, type: "message_seen", message_id: "m-1", musician_id: "ana" });
    expect(got).toEqual([{ v: 1, type: "message", message_id: "m-1", from: "Engineer", text: "Chorus again" }]);
    expect(seen).toEqual([{ v: 1, type: "message_seen", message_id: "m-1", musician_id: "ana" }]);
    autoOk(sock);
    await core.messageSeen("m-1");
    expect(sock.last("message.seen")).toMatchObject({ v: 1, type: "message.seen", message_id: "m-1" });
    expect(isClientMsg(sock.last("message.seen"))).toBe(true);
    core.close();
  });
});

describe("phases 3 to 6 over the ws client (CORE-API 11, 2026-11-30)", () => {
  it("goNext sends transport.go_next with the fade length only when it is given", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    const leader = createWsLeaderApi(client);
    await leader.goNext();
    expect(sock.last("transport.go_next")).toMatchObject({ v: 1, type: "transport.go_next" });
    expect(sock.last("transport.go_next").fade_ms).toBeUndefined();
    await leader.goNext(2500);
    expect(sock.last("transport.go_next")).toMatchObject({ fade_ms: 2500 });
  });

  it("setClick sends the click, its tempo and its beats, and only what it is given", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    const leader = createWsLeaderApi(client);
    await leader.setClick(true);
    expect(sock.last("transport.click")).toMatchObject({ v: 1, on: true });
    expect(sock.last("transport.click").bpm).toBeUndefined();
    await leader.setClick(true, 96, 3);
    expect(sock.last("transport.click")).toMatchObject({ on: true, bpm: 96, beats: 3 });
    await leader.setClick(false);
    expect(sock.last("transport.click")).toMatchObject({ on: false });
  });

  it("jumpBlock sends the block id and seekArr the arrangement position", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    const leader = createWsLeaderApi(client);
    await leader.jumpBlock("blk-2", "bar");
    expect(sock.last("transport.jump")).toMatchObject({ block_id: "blk-2", at: "bar" });
    expect(sock.last("transport.jump").section_id).toBeUndefined();
    await leader.seekArr(480000);
    expect(sock.last("transport.seek")).toMatchObject({ arr_position: 480000 });
    expect(sock.last("transport.seek").position).toBeUndefined();
  });

  it("stem commands carry the song, the stem and only the fields that change; pad and cues carry their own names", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    const desk = createWsDeskApi(client);
    await desk.setStem("s", "keys-1", { db: -3 });
    expect(sock.last("tracks.set_stem")).toMatchObject({ song_id: "s", stem_id: "keys-1", db: -3 });
    expect(sock.last("tracks.set_stem").mute).toBeUndefined();
    await desk.setStem("s", "keys-1", { mute: true });
    expect(sock.last("tracks.set_stem")).toMatchObject({ mute: true });
    expect(sock.last("tracks.set_stem").db).toBeUndefined();
    await desk.keepStems("s");
    expect(sock.last("tracks.keep_stems")).toMatchObject({ song_id: "s" });
    await desk.resetStems("s");
    expect(sock.last("tracks.reset_stems")).toMatchObject({ song_id: "s" });
    await desk.setPad({ on: true, padId: "ambient", key: "follow", db: -12, fadeMs: 5000 });
    expect(sock.last("pad.set")).toMatchObject({ on: true, pad_id: "ambient", key: "follow", db: -12, fade_ms: 5000 });
    await desk.setPlayerCues({ on: true, pack: "words", db: -6 });
    expect(sock.last("settings.set")).toMatchObject({ player: { cues: { on: true, pack: "words", db: -6 } } });
    for (const t of ["tracks.set_stem", "tracks.keep_stems", "tracks.reset_stems", "pad.set"]) expect(isClientMsg(sock.last(t)), t).toBe(true);
  });

  it("renderCopy waits for the new song id like an import, and renderCancel stops the job", async () => {
    const { client, sock } = await online();
    autoOk(sock, (m) => (m.type === "song.render_copy" ? { song_id: "s-a70" } : {}));
    const desk = createWsDeskApi(client);
    expect(await desk.renderCopy("s", -2, 100)).toEqual({ song_id: "s-a70" });
    expect(sock.last("song.render_copy")).toMatchObject({ song_id: "s", semitones: -2, tempo_pct: 100 });
    await desk.renderCancel();
    expect(sock.last("song.render_cancel")).toMatchObject({ v: 1, type: "song.render_cancel" });
  });

  it("a render reply without the new song id is a ProtocolError", async () => {
    const { client, sock } = await online();
    autoOk(sock);
    await expect(createWsDeskApi(client).renderCopy("s", 2, 100)).rejects.toBeInstanceOf(ProtocolError);
  });
});
