// @vitest-environment jsdom
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createCore } from "../core/core";
import { fakeNet, MemoryStorage, type FakeSocket } from "../core/fake-socket";
import { App } from "./App";
import { createFakeSession } from "./fake";
import { Leader } from "./Leader";
import { createPhoneSession } from "./session";
import type { PhoneMeters } from "./session";
import { SessionContext } from "./ui";

const welcome = (role: string | null) => ({
  v: 1, type: "welcome", server_version: "t", protocol: 1, role, musician_id: null,
  musicians: [{ id: "ana", name: "Ana", role: "leader", joined: false }, { id: "ben", name: "Ben", role: "musician", joined: false }],
});
const send = (db: number | null) => ({ db, mute: false, pan: 0 });
const STATE = {
  v: 1, type: "state", musician: { id: "ana", name: "Ana", role: "leader" },
  mix: { sends: { "in:1": send(-6), click: send(-12) }, me: [], master_db: -10, tone: "natural", ceiling_db: -6, buffer: "balanced" },
  transport: { state: "stopped", song_id: null, setlist_id: null, index: null, position: 0, section_id: null, bar: null, beat: null, pending: null, by: null },
  setlist: { id: null, index: null, items: [] }, ears_faded: false, stage_locked: false, device: { ok: true, reason: null },
};

/** answers like the server: welcome to hello, ok with the result fields to every command, state after join */
function serve(sock: FakeSocket) {
  let role: string | null = null;
  const results: Record<string, object> = {
    join: { token: "tok" }, pin: { token: "ptok" }, "audio.ticket": { ticket: "tk1" },
    set_send: { applied_db: -3 }, set_pan: { applied_pos: 0.5 },
  };
  const raw = sock.send.bind(sock);
  sock.send = (d: string) => {
    raw(d);
    const m = JSON.parse(d);
    queueMicrotask(() => {
      if (m.type === "hello") return sock.receive(welcome(role));
      if (m.id === undefined) return;
      sock.receive({ v: 1, type: "ok", re: m.id, ...results[m.type] });
      if (m.type === "join") sock.receive(STATE);
      if (m.type === "pin") role = "leader";
    });
  };
}

async function rig() {
  const net = fakeNet();
  const core = createCore({ mock: false, app: "phone", client: { socket: net.factory, storage: new MemoryStorage(), pingMs: 600000 } });
  const session = createPhoneSession(core, { baseUrl: "https://pc:8843" });
  const sock = net.last();
  serve(sock);
  sock.open();
  await vi.waitFor(() => expect(session.getView().musicians).toHaveLength(2));
  return { core, session, sock, net };
}

let open: { close(): void } | null = null;
afterEach(() => { cleanup(); open?.close(); open = null; vi.unstubAllGlobals(); });

describe("phone session over the core", () => {
  it("join takes the seat, mix setters resolve the applied values, and Engineer's mix sends reset_mix", async () => {
    const { core, session, sock } = await rig();
    open = core;
    await session.join("ana");
    expect(sock.last("join")).toMatchObject({ musician_id: "ana" });
    expect(session.getView().musician).toEqual({ id: "ana", name: "Ana", role: "leader" });
    expect(await session.mix.setSend("in:1", 20)).toBe(-3);
    expect(await session.mix.setPan("in:1", 2)).toBe(0.5);
    await session.engineersMix();
    expect(sock.last("reset_mix")).toMatchObject({ type: "reset_mix" });
  });

  it("a meters push reaches the listeners with silence as a very low level; an engineer-form push is ignored", async () => {
    const { core, session, sock } = await rig();
    open = core;
    const seen: PhoneMeters[] = [];
    session.onMeters((m) => seen.push(m));
    sock.receive({ v: 1, type: "meters", sources: { "in:1": -12, click: null }, mix: [-6, null] });
    sock.receive({ v: 1, type: "meters", inputs: { "1": -3 }, groups: {}, mixes: {}, limiter_gr: {} });
    expect(seen).toEqual([{ sources: { "in:1": -12, click: -120 }, mix: [-6, -120] }]);
  });

  it("the leader PIN sends pin and then shows the leader controls", async () => {
    const { core, session, sock } = await rig();
    open = core;
    await session.join("ana");
    expect(session.getView().isLeader).toBe(false);
    await session.enterLeaderPin("123456");
    expect(sock.last("pin")).toMatchObject({ role: "leader", pin: "123456" });
    expect(session.getView().isLeader).toBe(true);
  });

  it("a typed address for another server opens that server; a malformed one is refused", async () => {
    const net = fakeNet();
    const core = createCore({ mock: false, app: "phone", client: { socket: net.factory, storage: new MemoryStorage(), pingMs: 600000 } });
    open = core;
    const navigate = vi.fn();
    const session = createPhoneSession(core, { baseUrl: "https://pc:8843", navigate });
    await session.setServer("192.168.1.20:8843");
    expect(navigate).toHaveBeenCalledWith("https://192.168.1.20:8843");
    await expect(session.setServer("not an address!")).rejects.toThrow("That does not look like an address.");
  });
});

describe("the catalog's section times on the leader's phone (CORE-API 11, 2026-12-01)", () => {
  const INTRO = { id: "intro", kind: "intro", label: "Intro" };
  const VERSE = { id: "verse-1", kind: "verse", label: "Verse 1" };
  const filled = (tile: Element) => Number(/scaleX\((.+)\)/.exec(tile.querySelector<HTMLElement>(".lsprog i")!.style.transform)![1]);
  /** the Leader screen over the live session, the song held 8 s into its first section (it waits for its audio) */
  async function leader(sections: object[]) {
    const { core, session, sock } = await rig();
    open = core;
    await session.join("ana");
    await session.enterLeaderPin("123456");
    sock.receive({
      ...STATE, catalog: { songs: [{ id: "gg", title: "Gentle Hill", artist: "A", key: "G", bpm: 72, length_samples: 3_000_000, sections }], setlists: [] },
      transport: { ...STATE.transport, state: "playing", waiting: true, song_id: "gg", position: 48_000 + 8 * 48_000, section_id: "intro", bar: 3, queue: [], repeat: null },
    });
    render(createElement(SessionContext.Provider, { value: session }, createElement(Leader)));
    const tile = (label: string) => screen.getByRole("button", { name: "Jump to " + label });
    return { sock, tile };
  }

  it("each tile says its length, and the playing one is filled as far as the song is in it", async () => {
    const { tile } = await leader([{ ...INTRO, start_sample: 48_000, end_sample: 48_000 + 16 * 48_000 }, { ...VERSE, start_sample: 17 * 48_000, end_sample: 37 * 48_000 }]);
    expect(tile("Intro").textContent).toBe("Intro0:16");
    expect(tile("Verse 1").textContent).toBe("Verse 10:20");
    expect(filled(tile("Intro"))).toBeCloseTo(0.5, 2);
  });

  it("an older server that sends no times: no length and no progress, and a tap still jumps", async () => {
    const { sock, tile } = await leader([INTRO, VERSE]);
    expect(tile("Intro").textContent).toBe("Intro");
    expect(tile("Intro").getAttribute("aria-current")).toBe("true");
    expect(filled(tile("Intro"))).toBe(0);
    fireEvent.click(tile("Verse 1"));
    expect(sock.last("transport.jump")).toMatchObject({ section_id: "verse-1", at: "bar" });
  });
});

describe("the banner when the engineer fades everyone", () => {
  it("says the sound comes back when the engineer brings it back, not on its own", async () => {
    const session = createFakeSession();
    render(createElement(App, { session }));
    fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
    await screen.findByRole("button", { name: "Settings" });
    await act(async () => { session.patchView({ ears_faded: true }); });
    expect(screen.getByText("The engineer has faded everyone's sound. It comes back when the engineer brings it back.")).toBeTruthy();
  });
});

describe("a name that another phone is listening on", () => {
  it("says to ask the engineer to free it, and Start stays off for that name", async () => {
    const session = createFakeSession({ seatTaken: true });
    render(createElement(App, { session }));
    fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
    expect(screen.getByText("Ana is listening on another phone. Ask the engineer to free it (Musicians, Release), or pick another name.")).toBeTruthy();
    const start = screen.getByRole("button", { name: "Start listening" });
    expect(start.getAttribute("aria-disabled")).toBe("true");
    expect(screen.getByText("Ana is listening on another phone.")).toBeTruthy();
    await act(async () => { fireEvent.click(start); });
    expect(session.calls.filter((c) => c.startsWith("join"))).toEqual([]);
  });
});

describe("the engineer frees this phone's name (close 4001)", () => {
  it("stops the sound, does not rejoin, and shows the Join screen with a plain notice", async () => {
    class FakeContext {
      sampleRate = 48000;
      currentTime = 0;
      destination = {};
      baseLatency = 0.01;
      outputLatency = 0.01;
      audioWorklet = undefined;
      resume() { return Promise.resolve(); }
      close() { return Promise.resolve(); }
      createScriptProcessor() { return { connect() {}, disconnect() {}, onaudioprocess: null }; }
    }
    class FakeAudioSocket {
      readyState = 0;
      binaryType = "";
      onopen: (() => void) | null = null;
      onmessage: ((ev: { data: unknown }) => void) | null = null;
      onclose: (() => void) | null = null;
      onerror: (() => void) | null = null;
      send() { /* the audio socket is not part of this test */ }
      close() { /* never opened */ }
    }
    vi.stubGlobal("AudioContext", FakeContext);
    vi.stubGlobal("WebSocket", FakeAudioSocket);
    const net = fakeNet();
    const storage = new MemoryStorage();
    const core = createCore({ mock: false, app: "phone", client: { socket: net.factory, storage, pingMs: 600000 } });
    open = core;
    const session = createPhoneSession(core, { baseUrl: "https://pc:8843" });
    const sock = net.last();
    serve(sock);
    sock.open();
    await vi.waitFor(() => expect(session.getView().musicians).toHaveLength(2));
    render(createElement(App, { session }));
    fireEvent.click(await screen.findByRole("radio", { name: /Ana/ }));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
    await screen.findByRole("button", { name: "Settings" }); // the phone is listening
    expect(storage.getItem("wedgeless.token")).not.toBeNull();
    // the desk frees the seat: the server closes /ws with 4001
    await act(async () => { sock.onclose?.({ code: 4001, reason: "seat taken over or released" }); });
    expect(await screen.findByText("The engineer freed your name. Pick your name to start again.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Settings" })).toBeNull(); // back to the Join screen
    expect(session.getView().ownId).toBeNull(); // the name is not picked for this phone
    expect(storage.getItem("wedgeless.token")).toBeNull();
    expect(net.sockets).toHaveLength(1); // no going back to the server by itself
    await new Promise((r) => setTimeout(r, 350));
    expect(net.sockets).toHaveLength(1);
    // "Pick your name to start again" works: Start opens a new socket, joins and listens
    fireEvent.click(await screen.findByRole("radio", { name: /Ana/ }));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
    await vi.waitFor(() => expect(net.sockets).toHaveLength(2));
    const again = net.last();
    serve(again);
    await act(async () => { again.open(); });
    await screen.findByRole("button", { name: "Settings" });
    expect(screen.queryByText("The engineer freed your name. Pick your name to start again.")).toBeNull();
  });
});

describe("Join screen with no musicians yet", () => {
  it("asks the server for the list again every few seconds, shows it when the engineer adds a musician, and stops once it is there", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      const net = fakeNet();
      const core = createCore({ mock: false, app: "phone", client: { socket: net.factory, storage: new MemoryStorage(), pingMs: 600000 } });
      open = core;
      const session = createPhoneSession(core, { baseUrl: "https://pc:8843" });
      const sock = net.last();
      let list: object[] = [];
      const raw = sock.send.bind(sock);
      sock.send = (d: string) => {
        raw(d);
        const m = JSON.parse(d);
        if (m.type === "hello") queueMicrotask(() => sock.receive({ ...welcome(null), musicians: list }));
      };
      sock.open();
      render(createElement(App, { session }));
      await screen.findByText("Found your band's server");
      const hellos = () => sock.msgs().filter((m) => m.type === "hello").length;
      expect(hellos()).toBe(1);
      list = [{ id: "ana", name: "Ana", role: "leader", joined: false }];
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      await screen.findByRole("radio", { name: /Ana/ });
      const seen = hellos();
      expect(seen).toBeGreaterThan(1);
      await act(async () => { await vi.advanceTimersByTimeAsync(30000); });
      expect(hellos()).toBe(seen); // the list is there: no more asking
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops asking when the screen is left", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      const net = fakeNet();
      const core = createCore({ mock: false, app: "phone", client: { socket: net.factory, storage: new MemoryStorage(), pingMs: 600000 } });
      open = core;
      const session = createPhoneSession(core, { baseUrl: "https://pc:8843" });
      const sock = net.last();
      const raw = sock.send.bind(sock);
      sock.send = (d: string) => {
        raw(d);
        if (JSON.parse(d).type === "hello") queueMicrotask(() => sock.receive({ ...welcome(null), musicians: [] }));
      };
      sock.open();
      const { unmount } = render(createElement(App, { session }));
      await screen.findByText("Found your band's server");
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      const hellos = () => sock.msgs().filter((m) => m.type === "hello").length;
      const seen = hellos();
      expect(seen).toBeGreaterThan(1);
      unmount();
      await act(async () => { await vi.advanceTimersByTimeAsync(30000); });
      expect(hellos()).toBe(seen);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("Start listening tap", () => {
  it("creates the AudioContext inside the tap, before join or any await", async () => {
    let made = 0;
    class FakeContext {
      sampleRate = 48000;
      destination = {};
      audioWorklet = { addModule: () => Promise.resolve() };
      constructor() { made++; }
      resume() { return Promise.resolve(); }
      close() { return Promise.resolve(); }
    }
    vi.stubGlobal("AudioContext", FakeContext);
    const { core, session, sock } = await rig();
    open = core;
    render(createElement(App, { session }));
    fireEvent.click(await screen.findByRole("radio", { name: /Ana/ }));
    expect(made).toBe(0);
    fireEvent.click(screen.getByRole("button", { name: "Start listening" }));
    expect(made).toBe(1); // synchronously: nothing awaited yet
    expect(sock.msgs().some((m) => m.type === "join")).toBe(false);
    await act(async () => { await vi.waitFor(() => expect(sock.last("join")).toMatchObject({ musician_id: "ana" })); });
    expect(made).toBe(1);
  });
});

describe("phone view from the state", () => {
  it("lists the sources in one fixed order with the engineer's names, whatever order the mix keys arrive in", async () => {
    const { core, session, sock } = await rig();
    open = core;
    await session.join("ana");
    const named = [{ source: "in:1", name: "Kick", role: "drums", color: "#fff" }, { source: "click", name: "Click", role: "tracks", color: "#fff" }];
    sock.receive({ ...STATE, sources: named });
    const first = session.getView().sources.map((x) => x.id);
    sock.receive({ ...STATE, sources: named, mix: { ...STATE.mix, sends: { click: send(-12), "in:1": send(-6) } } });
    expect(session.getView().sources.map((x) => x.id)).toEqual(first);
    expect(session.getView().sources.map((x) => x.name)).toEqual(["Kick", "Click"]);
    sock.receive({ ...STATE, mix: { ...STATE.mix, sends: { "in:2": send(0), "in:1": send(0), click: send(0) } } });
    const a = session.getView().sources.map((x) => x.id);
    sock.receive({ ...STATE, mix: { ...STATE.mix, sends: { click: send(0), "in:1": send(0), "in:2": send(0) } } });
    expect(session.getView().sources.map((x) => x.id)).toEqual(a);
  });

  it("a leader sees every stem group of the mix, at 0 dB until its house level was set", async () => {
    const { core, session, sock } = await rig();
    open = core;
    await session.join("ana");
    sock.receive({
      ...STATE,
      sources: [{ source: "grp:bass", name: "Bass", role: "bass", color: "#fff" }, { source: "grp:drums", name: "Drums", role: "drums", color: "#fff" }, { source: "click", name: "Click", role: "tracks", color: "#fff" }],
      mix: { ...STATE.mix, sends: { "grp:bass": send(-6), "grp:drums": send(-6), click: send(-6) } },
      group_levels: { bass: -3 },
    });
    expect(session.getView().groups).toEqual([{ id: "bass", name: "Bass", db: -3 }, { id: "drums", name: "Drums", db: 0 }]);
  });

});