import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fakeNet, MemoryStorage, type FakeSocket } from "./fake-socket";
import { ConnectionLostError, isServerError, ServerError, WsClient } from "./ws-client";

let clock = 1_000_000;
const welcome = (extra: object = {}) => ({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null, ...extra });

function setup() {
  const net = fakeNet();
  const storage = new MemoryStorage();
  const client = new WsClient({ app: "phone", version: "0", ua: "t", storage, socket: net.factory, now: () => clock });
  return { net, storage, client };
}
/** connects and answers hello */
async function online(s: ReturnType<typeof setup>, w: object = {}) {
  const p = s.client.connect("https://pc:8843");
  s.net.last().open();
  s.net.last().receive(welcome(w));
  await p;
  return s.net.last();
}
const idOf = (sock: FakeSocket, type: string) => sock.last(type).id as number;

beforeEach(() => { vi.useFakeTimers(); clock = 1_000_000; });
afterEach(() => vi.useRealTimers());

describe("ws client", () => {
  it("says hello with the stored token and joins with the stored token of that musician; join stores the new token", async () => {
    const s = setup();
    s.storage.setItem("wedgeless.token", "k-old");
    s.storage.setItem("wedgeless.token_musician", "ana");
    const sock = await online(s);
    expect(sock.url).toBe("wss://pc:8843/ws");
    expect(sock.last("hello").token).toBe("k-old");
    const j = s.client.join("ana");
    expect(sock.last("join")).toMatchObject({ musician_id: "ana", token: "k-old" });
    sock.receive({ v: 1, type: "ok", re: idOf(sock, "join"), token: "k-new" });
    await j;
    expect(s.storage.getItem("wedgeless.token")).toBe("k-new");
  });

  it("does not send another musician's token with join", async () => {
    const s = setup();
    s.storage.setItem("wedgeless.token", "k-ana");
    s.storage.setItem("wedgeless.token_musician", "ana");
    const sock = await online(s);
    void s.client.join("ben");
    expect(sock.last("join").token).toBeNull();
  });

  it("reconnects with backoff after a drop and says hello again with the stored token", async () => {
    const s = setup();
    const sock = await online(s);
    const j = s.client.join("ana");
    sock.receive({ v: 1, type: "ok", re: idOf(sock, "join"), token: "k-1" });
    await j;
    const delays: number[] = [];
    sock.drop();
    expect(s.client.getStatus()).toBe("reconnecting");
    expect(s.net.sockets).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(249);
    expect(s.net.sockets).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(s.net.sockets).toHaveLength(2);
    // the server is still down: the second attempt waits longer
    s.net.last().drop();
    await vi.advanceTimersByTimeAsync(499);
    expect(s.net.sockets).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(s.net.sockets).toHaveLength(3);
    delays.push(1);
    s.net.last().open();
    expect(s.net.last().last("hello").token).toBe("k-1");
    s.net.last().receive(welcome({ musician_id: "ana", role: "leader" }));
    expect(s.client.getStatus()).toBe("open");
    expect(s.client.getRole()).toBe("leader");
  });

  it("claims the seat again when the server no longer knows the token (welcome without the musician)", async () => {
    const s = setup();
    const sock = await online(s);
    const j = s.client.join("ana");
    sock.receive({ v: 1, type: "ok", re: idOf(sock, "join"), token: "k-1" });
    await j;
    sock.drop();
    await vi.advanceTimersByTimeAsync(250);
    s.net.last().open();
    s.net.last().receive(welcome());
    expect(s.net.last().last("join").musician_id).toBe("ana");
  });

  it("pings every 2 s and takes the clock offset from the lowest round trip of the last 10", async () => {
    const s = setup();
    const sock = await online(s);
    const pong = (rtt: number, offsetUs: number) => {
      const ping = sock.msgs().filter((m) => m.type === "ping").at(-1)!;
      const tc = ping.t_client as number;
      clock = tc + rtt;
      // server time at the midpoint = (tc + rtt / 2) * 1000 + offset
      sock.receive({ v: 1, type: "pong", t_client: tc, t_server_us: (tc + rtt / 2) * 1000 + offsetUs });
    };
    const pings = () => sock.msgs().filter((m) => m.type === "ping").length;
    expect(pings()).toBe(1);
    pong(40, 5000);
    clock += 2000; await vi.advanceTimersByTimeAsync(2000);
    expect(pings()).toBe(2);
    pong(8, 7000); // the lowest round trip
    clock += 2000; await vi.advanceTimersByTimeAsync(2000);
    pong(60, 9000);
    expect(s.client.clockOffsetUs()).toBeCloseTo(7000, 3);
    expect(s.client.rttMs()).toBe(60);
    // nine more slow samples push the 8 ms one out of the window of 10
    for (let i = 0; i < 9; i++) {
      clock += 2000; await vi.advanceTimersByTimeAsync(2000);
      pong(30 + i, 1000 * i);
    }
    expect(s.client.clockOffsetUs()).toBeCloseTo(0, 3); // the best of the last 10 is now rtt 30, offset 0
  });

  it("a gap in the delta sequence sends hello again; deltas apply by path; the fresh state replaces the old", async () => {
    const s = setup();
    const sock = await online(s);
    sock.receive({ v: 1, type: "state", mix: { sends: { "in:1": { db: -3, mute: false, pan: 0 } }, me: [], master_db: 0, tone: "natural", ceiling_db: -6, buffer: "balanced" },
      transport: { state: "stopped" }, setlist: { id: null, index: null, items: [] }, ears_faded: false, stage_locked: false, device: { ok: true, reason: null } });
    sock.receive({ v: 1, type: "delta", seq: 5, changes: [{ path: ["mix", "sends", "in:1", "db"], value: -9 }] });
    expect(s.client.getState()!.mix!.sends["in:1"].db).toBe(-9);
    const hellos = () => sock.msgs().filter((m) => m.type === "hello").length;
    expect(hellos()).toBe(1);
    sock.receive({ v: 1, type: "delta", seq: 7, changes: [{ path: ["mix", "master_db"], value: -50 }] });
    expect(hellos()).toBe(2);
    expect(s.client.getState()!.mix!.master_db).toBe(0); // the delta after the gap is not applied
    sock.receive({ v: 1, type: "delta", seq: 8, changes: [{ path: ["mix", "master_db"], value: -40 }] });
    expect(s.client.getState()!.mix!.master_db).toBe(0); // still waiting for the fresh state
    sock.receive(welcome());
    sock.receive({ v: 1, type: "state", mix: { sends: {}, me: [], master_db: -2, tone: "natural", ceiling_db: -6, buffer: "balanced" },
      transport: { state: "stopped" }, setlist: { id: null, index: null, items: [] }, ears_faded: false, stage_locked: false, device: { ok: true, reason: null } });
    sock.receive({ v: 1, type: "delta", seq: 9, changes: [{ path: ["mix", "master_db"], value: -1 }] });
    expect(s.client.getState()!.mix!.master_db).toBe(-1);
    expect(hellos()).toBe(2);
  });

  it("error replies reject with a typed ServerError that keeps needs_confirm's token and outputs", async () => {
    const s = setup();
    const sock = await online(s);
    const p = s.client.request("routing.set", { patch: {} as never });
    sock.receive({ v: 1, type: "error", re: idOf(sock, "routing.set"), code: "needs_confirm", message: "click goes to house output 9", token: "c-7f3a", outputs: [9] });
    const e = await p.catch((x) => x);
    expect(isServerError(e, "needs_confirm")).toBe(true);
    expect(e).toBeInstanceOf(ServerError);
    expect(e).toMatchObject({ token: "c-7f3a", outputs: [9] });
  });

  it("a command sent while the socket is down, or waiting when it drops, rejects with ConnectionLostError", async () => {
    const s = setup();
    const sock = await online(s);
    const p = s.client.request("set_mute", { source: "in:1", on: true });
    sock.drop();
    await expect(p).rejects.toBeInstanceOf(ConnectionLostError);
    await expect(s.client.request("set_mute", { source: "in:1", on: true })).rejects.toBeInstanceOf(ConnectionLostError);
  });

  it("a socket that goes silent for 6 s is treated as lost and reconnects", async () => {
    const s = setup();
    await online(s);
    clock += 7000;
    await vi.advanceTimersByTimeAsync(2000);
    expect(s.client.getStatus()).toBe("reconnecting");
  });
});
