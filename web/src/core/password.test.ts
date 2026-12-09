import { describe, expect, it } from "vitest";
import { fakeNet, MemoryStorage } from "./fake-socket";
import { WsClient } from "./ws-client";

/** a client whose server answers hello with a welcome and join with ok, or with password_wrong */
async function joinWith(storage: MemoryStorage, wrong = false) {
  const net = fakeNet();
  const client = new WsClient({ app: "phone", version: "0", ua: "t", storage, socket: net.factory, now: () => 5_000_000, pingMs: 600000 });
  const connecting = client.connect("https://pc:8843");
  const sock = net.last();
  const raw = sock.send.bind(sock);
  sock.send = (d: string) => {
    raw(d);
    const m = JSON.parse(d);
    queueMicrotask(() => {
      if (m.type === "hello") sock.receive({ v: 1, type: "welcome", server_version: "t", protocol: 1, musicians: [], role: null, musician_id: null });
      if (m.type === "join") sock.receive(wrong ? { v: 1, type: "error", re: m.id, code: "password_wrong", message: "no" } : { v: 1, type: "ok", re: m.id, token: "k" });
    });
  };
  sock.open();
  await connecting;
  const result = await client.join("ana").then(() => null, (e: unknown) => e);
  return { sock, result };
}

describe("band password on join", () => {
  it("sends the remembered password with join; a second page load reuses it without typing", async () => {
    const storage = new MemoryStorage();
    const first = await joinWith(storage);
    expect(first.sock.last("join")).not.toHaveProperty("password");
    new WsClient({ app: "phone", version: "0", ua: "t", storage, socket: fakeNet().factory }).setBandPassword("grace42");
    const second = await joinWith(storage);
    expect(second.sock.last("join")).toMatchObject({ musician_id: "ana", password: "grace42" });
  });

  it("password_wrong rejects the join with that code", async () => {
    const storage = new MemoryStorage();
    storage.setItem("wedgeless.band_password", "nope");
    const { result } = await joinWith(storage, true);
    expect(result).toMatchObject({ code: "password_wrong" });
  });
});
