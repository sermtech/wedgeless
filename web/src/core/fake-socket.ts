// Test helper: a fake WebSocket and the factory that records every socket it makes.

import type { SocketFactory, SocketLike } from "./ws-client";

export class FakeSocket implements SocketLike {
  readyState = 0;
  binaryType = "blob";
  sent: string[] = [];
  onopen: SocketLike["onopen"] = null;
  onmessage: SocketLike["onmessage"] = null;
  onclose: SocketLike["onclose"] = null;
  onerror: SocketLike["onerror"] = null;
  constructor(readonly url: string) {}
  send(d: string) {
    this.sent.push(d);
  }
  close() {
    this.drop();
  }
  /** the network opened the socket */
  open() {
    this.readyState = 1;
    this.onopen?.();
  }
  /** the network lost the socket */
  drop() {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.onclose?.();
  }
  receive(msg: object) {
    this.onmessage?.({ data: JSON.stringify(msg) });
  }
  receiveBinary(b: Uint8Array) {
    this.onmessage?.({ data: b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) });
  }
  msgs(): Record<string, unknown>[] {
    return this.sent.map((s) => JSON.parse(s));
  }
  last(type: string): Record<string, unknown> {
    const m = this.msgs().filter((x) => x.type === type).at(-1);
    if (!m) throw new Error(`no ${type} sent`);
    return m;
  }
}

export function fakeNet(): { factory: SocketFactory; sockets: FakeSocket[]; last(): FakeSocket } {
  const sockets: FakeSocket[] = [];
  return {
    factory: (url) => {
      const s = new FakeSocket(url);
      sockets.push(s);
      return s;
    },
    sockets,
    last: () => sockets[sockets.length - 1],
  };
}

export class MemoryStorage {
  private m = new Map<string, string>();
  getItem(k: string) { return this.m.get(k) ?? null; }
  setItem(k: string, v: string) { this.m.set(k, v); }
  removeItem(k: string) { this.m.delete(k); }
}
