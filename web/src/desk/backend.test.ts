import { afterEach, describe, expect, it } from "vitest";
import { createCore } from "../core/core";
import { fakeNet, MemoryStorage, type FakeSocket } from "../core/fake-socket";
import { createDeskBackend, type DeskBackend } from "./backend";

const mixOf = () => ({ sends: { "in:1": { db: -6, mute: false, pan: 0 } }, me: [], master_db: 0, tone: "natural", ceiling_db: -6, buffer: "balanced" });
const STATE = {
  v: 1, type: "state",
  transport: { state: "stopped", song_id: null, setlist_id: null, index: null, position: 0, section_id: null, bar: null, beat: null, pending: null, by: null },
  setlist: { id: null, index: null, items: [] }, ears_faded: false, stage_locked: false, device: { ok: true, reason: null },
  mixes: { ana: mixOf() }, strips: {}, fx: { reverb: { flavor: "hall", params: {} }, delay: { flavor: "clean", params: {} } },
  group_levels: {}, library_groups: [{ id: "drums", name: "Drums" }, { id: "bass", name: "Bass guitar" }], patch: { schema: 1, inputs: [], outputs: [], house_delay_ms: 0, device: {} },
  safety: { default: { ceiling_db: -6, safe_start_db: -20, fade_in_ms: 4000 } },
  musicians: [{ id: "ana", name: "Ana", role: "leader", joined: true }],
  midi: { in_port: null, out_port: null, map: { schema: 1, in: [], out: {} } }, library_path: "C:/lib",
  catalog: { songs: [{ id: "s1", title: "Song One", artist: "A", key: "G", bpm: 72, length_samples: 1000, sections: [{ id: "v1", kind: "verse", label: "Verse 1" }] }], setlists: [{ id: "sun", name: "Sunday" }] },
  devices: [{ driver: "asio", name: "X-USB", inputs: 18, outputs: 18, rates: [48000] }],
  midi_ports: { in: ["MIDI A"], out: ["MIDI B"] },
  join: { url: "https://192.168.1.20:8843", http_url: "http://192.168.1.20:8842", wifi_name: "Stage WiFi", band_password: "grace42" },
};

function serve(sock: FakeSocket) {
  const raw = sock.send.bind(sock);
  sock.send = (d: string) => {
    raw(d);
    const m = JSON.parse(d);
    queueMicrotask(() => {
      if (m.type === "hello") return sock.receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, role: "engineer", musician_id: null, musicians: [] });
      if (m.id === undefined) return;
      const result = m.type === "mix.set_pan" ? { applied_pos: -0.5 } : m.type === "mix.set_send" ? { applied_db: 10 } : {};
      sock.receive({ v: 1, type: "ok", re: m.id, ...result });
    });
  };
}

let closer: { close(): void } | null = null;
afterEach(() => { closer?.close(); closer = null; });

async function rig(): Promise<{ backend: DeskBackend; sock: FakeSocket }> {
  const net = fakeNet();
  const core = createCore({ mock: false, app: "desk", client: { socket: net.factory, storage: new MemoryStorage(), pingMs: 600000 } });
  closer = core;
  const pending = createDeskBackend(core, "https://pc:8843");
  const sock = net.last();
  serve(sock);
  sock.open();
  await new Promise((r) => setTimeout(r, 0));
  sock.receive(STATE);
  return { backend: await pending, sock };
}

describe("desk backend over the core", () => {
  it("builds the snapshot from the engineer state: catalog, devices, MIDI ports and the join address", async () => {
    const { backend } = await rig();
    const s = backend.getSnapshot();
    expect(s.connected).toBe(true);
    expect(s.joinUrl).toBe("http://192.168.1.20:8842");
    expect(s.wifiName).toBe("Stage WiFi");
    expect(s.catalog.songs.map((x) => x.title)).toEqual(["Song One"]);
    expect(s.catalog.setlists).toEqual([{ id: "sun", name: "Sunday" }]);
    expect(s.catalog.devices[0]!.name).toBe("X-USB");
    expect(s.catalog.midiPorts).toEqual({ in: ["MIDI A"], out: ["MIDI B"] });
    expect(s.catalog.library.groups).toEqual([{ id: "drums", name: "Drums" }, { id: "bass", name: "Bass guitar" }]);
  });

  it("meters reach the meters store and notify only their listeners; phone stats and alerts reach the snapshot", async () => {
    const { backend, sock } = await rig();
    let calls = 0;
    let meterCalls = 0;
    backend.subscribe(() => calls++);
    backend.subscribeMeters(() => meterCalls++);
    sock.receive({ v: 1, type: "meters", inputs: { "1": -9 }, groups: { drums: -12 }, mixes: { ana: [-6, null] }, limiter_gr: { ana: 2 } });
    sock.receive({ v: 1, type: "meters", sources: { "in:1": -3 }, mix: [-3, -3] }); // a phone's form: not the desk's
    sock.receive({ v: 1, type: "stats", phones: [{ musician_id: "ana", buffer_ms: 40, underruns: 1, lost: 0, rtt_ms: 5, output_latency_ms: null, latency_ms: 48, last_seen: 1 }] });
    sock.receive({ v: 1, type: "alert", level: "warn", text: "device lost" });
    const s = backend.getSnapshot();
    expect(backend.getMeters().inputs).toEqual({ "1": -9 });
    expect(backend.getMeters().limiter_gr).toEqual({ ana: 2 });
    expect(s.phones[0]!.underruns).toBe(1);
    expect(s.alerts.map((a) => a.text)).toEqual(["device lost"]);
    expect(meterCalls).toBe(1);
    expect(calls).toBe(2);
  });

  it("sends tone, default-mix save and effect send; resolves the applied pan and level; stage control goes through the same socket", async () => {
    const { backend, sock } = await rig();
    await backend.api.setMixTone("ana", "brighter");
    await backend.api.setMixDefault("ana");
    await backend.api.setFxSend(1, "delay", 3);
    expect(await backend.api.setMixPan("ana", "in:1", -1)).toBe(-0.5);
    expect(await backend.api.setMixSend("ana", "in:1", 14)).toBe(10);
    await backend.api.stop("now");
    expect(sock.last("mix.set_tone")).toMatchObject({ musician_id: "ana", tone: "brighter" });
    expect(sock.last("mix.set_default")).toMatchObject({ musician_id: "ana" });
    expect(sock.last("strip.set_fx_send")).toMatchObject({ input: 1, fx: "delay", db: 3 });
    expect(sock.last("transport.stop")).toMatchObject({ when: "now" });
  });
});
