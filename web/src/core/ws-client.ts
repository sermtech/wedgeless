// The /ws control client (CORE-API sections 2, 3 and 5): hello with the stored token, join, requests with typed
// rejections, ping every 2 s with the clock offset from the lowest round trip of the last 10, delta gap -> hello
// again, reconnect with backoff. One socket per phone: a second /ws would take over the seat of the first.

import { PROTOCOL_VERSION } from "./protocol";
import type {
  AlertMsg, ClientMsg, ClientMsgType, DeltaChange, DeviceErrorReason, ErrorCode, ErrorMsg, OkMsg, Role, ServerMsg,
  WelcomeMsg,
} from "./protocol";
import type { ConnectionStatus, CoreState } from "./types";

// ---- sockets (injectable for tests) ----

export interface SocketLike {
  readyState: number;
  binaryType: string;
  send(data: string): void;
  close(): void;
  onopen: ((ev?: unknown) => void) | null;
  onmessage: ((ev: { data: unknown }) => void) | null;
  onclose: ((ev?: unknown) => void) | null;
  onerror: ((ev?: unknown) => void) | null;
}
export type SocketFactory = (url: string) => SocketLike;
export const OPEN = 1;
export const defaultSocketFactory: SocketFactory = (url) => new WebSocket(url) as unknown as SocketLike;

/** http(s)://host:port (or "" for this page's origin) + path -> ws(s)://host:port/path */
export function wsUrl(baseUrl: string, path: string): string {
  const base = baseUrl === "" ? globalThis.location.origin : baseUrl;
  return base.replace(/^http/, "ws").replace(/\/+$/, "") + path;
}

export interface StorageLike {
  getItem(k: string): string | null;
  setItem(k: string, v: string): void;
  removeItem(k: string): void;
}

// ---- typed rejections ----

/** the server answered a command with an error reply */
export class ServerError extends Error {
  readonly code: ErrorCode;
  readonly re: number | null;
  readonly reason?: DeviceErrorReason;
  /** needs_confirm: the confirm token */
  readonly token?: string;
  /** needs_confirm: the house outputs involved */
  readonly outputs?: number[];
  readonly extra: Record<string, unknown>;
  constructor(m: ErrorMsg) {
    super(m.message);
    this.name = "ServerError";
    this.code = m.code;
    this.re = m.re;
    this.reason = m.reason;
    this.token = m.token;
    this.outputs = m.outputs;
    this.extra = m;
  }
}
export const isServerError = (e: unknown, code?: ErrorCode): e is ServerError =>
  e instanceof ServerError && (code === undefined || e.code === code);

/** the socket closed (or was never open) while a command was waiting or being sent */
export class ConnectionLostError extends Error {
  constructor(message = "not connected") {
    super(message);
    this.name = "ConnectionLostError";
  }
}
export class RequestTimeoutError extends Error {
  constructor(type: string) {
    super(`no reply to ${type}`);
    this.name = "RequestTimeoutError";
  }
}
/** the server's reply broke the contract (for example no applied_db) */
export class ProtocolError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ProtocolError";
  }
}

export type Fields<T extends ClientMsgType> = Omit<Extract<ClientMsg, { type: T }>, "v" | "type" | "id">;

export interface WsClientOptions {
  app: string;
  version: string;
  ua?: string;
  /** default: localStorage */
  storage?: StorageLike | null;
  socket?: SocketFactory;
  /** epoch ms with a fraction (the clock t_client is read from) */
  now?: () => number;
  pingMs?: number;
  /** no message for this long -> the socket counts as dead (the server drops after 6 s) */
  deadAfterMs?: number;
  requestTimeoutMs?: number;
  backoffBaseMs?: number;
  backoffMaxMs?: number;
}

const TOKEN_KEY = "wedgeless.token";
const TOKEN_MUSICIAN_KEY = "wedgeless.token_musician";
const PASSWORD_KEY = "wedgeless.band_password";
const CLOCK_WINDOW = 10;
/** the server closed /ws with this code: the engineer freed this phone's seat (or another phone took it over) */
export const RELEASED_CLOSE = 4001;

/** the code of a close event, null when there is none (the browser reports 1006 for a lost socket) */
function closeCode(ev: unknown): number | null {
  const c = (ev as { code?: unknown } | null | undefined)?.code;
  return typeof c === "number" ? c : null;
}

interface Pending {
  resolve: (m: never) => void;
  reject: (e: unknown) => void;
  timer: ReturnType<typeof setTimeout>;
  hello: boolean;
}

export function setPath(root: unknown, path: (string | number)[], value: unknown): unknown {
  if (path.length === 0) return value;
  const [k, ...rest] = path;
  const base = (root ?? (typeof k === "number" ? [] : {})) as Record<string | number, unknown>;
  const copy: Record<string | number, unknown> = Array.isArray(base) ? (base.slice() as never) : { ...base };
  copy[k] = setPath(base[k], rest, value);
  return copy;
}

export class WsClient {
  private readonly o: Required<Omit<WsClientOptions, "storage" | "ua">> & { storage: StorageLike | null; ua: string };
  private baseUrl: string | null = null;
  private sock: SocketLike | null = null;
  private sockWelcomed = false;
  private status: ConnectionStatus = "closed";
  private everWelcomed = false;
  private closedByUser = true;
  private nextId = 1;
  private pending = new Map<number, Pending>();
  private connectWaiter: { resolve: (w: WelcomeMsg) => void; reject: (e: unknown) => void } | null = null;
  private connectPromise: Promise<WelcomeMsg> | null = null;
  private attempt = 0;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private lastRx = 0;
  private welcome: WelcomeMsg | null = null;
  private state: CoreState | null = null;
  private lastSeq: number | null = null;
  private awaitingState = false;
  private joinedId: string | null = null;
  private clock: { rtt: number; offsetUs: number }[] = [];
  private lastRtt: number | null = null;
  private readonly stateCbs = new Set<(s: CoreState) => void>();
  private readonly statusCbs = new Set<(s: ConnectionStatus) => void>();
  private readonly msgCbs = new Set<(m: ServerMsg | { type: string; [k: string]: unknown }) => void>();
  private readonly errorCbs = new Set<(e: unknown) => void>();

  constructor(opts: WsClientOptions) {
    this.o = {
      app: opts.app,
      version: opts.version,
      ua: opts.ua ?? globalThis.navigator?.userAgent ?? "",
      storage: opts.storage === undefined ? (globalThis.localStorage ?? null) : opts.storage,
      socket: opts.socket ?? defaultSocketFactory,
      now: opts.now ?? (() => performance.timeOrigin + performance.now()),
      pingMs: opts.pingMs ?? 2000,
      deadAfterMs: opts.deadAfterMs ?? 6000,
      requestTimeoutMs: opts.requestTimeoutMs ?? 5000,
      backoffBaseMs: opts.backoffBaseMs ?? 250,
      backoffMaxMs: opts.backoffMaxMs ?? 5000,
    };
  }

  // ---- public state ----

  getStatus(): ConnectionStatus {
    return this.status;
  }
  /** true while the socket is open and the server has said welcome */
  get isOpen(): boolean {
    return this.sock !== null && this.sock.readyState === OPEN && this.sockWelcomed;
  }
  getWelcome(): WelcomeMsg | null {
    return this.welcome;
  }
  getRole(): Role | null {
    return this.welcome?.role ?? null;
  }
  getState(): CoreState | null {
    return this.state;
  }
  getJoinedId(): string | null {
    return this.joinedId;
  }
  onState(cb: (s: CoreState) => void): () => void {
    this.stateCbs.add(cb);
    return () => this.stateCbs.delete(cb);
  }
  onStatus(cb: (s: ConnectionStatus) => void): () => void {
    this.statusCbs.add(cb);
    return () => this.statusCbs.delete(cb);
  }
  /** every server push and reply-less message (alert, stats, meters, ...) */
  onMessage(cb: (m: ServerMsg | { type: string; [k: string]: unknown }) => void): () => void {
    this.msgCbs.add(cb);
    return () => this.msgCbs.delete(cb);
  }
  /** problems with no caller to reject to: bad JSON, an error push without a request */
  onError(cb: (e: unknown) => void): () => void {
    this.errorCbs.add(cb);
    return () => this.errorCbs.delete(cb);
  }
  onAlert(cb: (a: AlertMsg) => void): () => void {
    return this.onMessage((m) => {
      if (m.type === "alert") cb(m as AlertMsg);
    });
  }

  // ---- clock ----

  /** server clock minus this clock, microseconds, from the lowest round trip of the last 10 pongs */
  clockOffsetUs(): number | null {
    if (this.clock.length === 0) return null;
    return this.clock.reduce((best, s) => (s.rtt < best.rtt ? s : best)).offsetUs;
  }
  /** the server's monotonic clock now, microseconds */
  serverNowUs(): number | null {
    const off = this.clockOffsetUs();
    return off === null ? null : this.o.now() * 1000 + off;
  }
  /** the latest round trip, ms */
  rttMs(): number | null {
    return this.lastRtt;
  }

  // ---- connection ----

  /** opens /ws and says hello; resolves with the first welcome. Keeps retrying with backoff while the server is away. */
  connect(baseUrl: string): Promise<WelcomeMsg> {
    if (this.baseUrl !== null && this.baseUrl !== baseUrl && this.status !== "closed") {
      throw new Error(`already connected to ${this.baseUrl}`);
    }
    if (this.isOpen && this.welcome) return Promise.resolve(this.welcome);
    if (this.connectPromise) return this.connectPromise;
    this.baseUrl = baseUrl;
    this.connectPromise = new Promise<WelcomeMsg>((resolve, reject) => {
      this.connectWaiter = { resolve, reject };
    });
    if (this.closedByUser) {
      this.closedByUser = false;
      this.setStatus("connecting");
      this.openSocket();
    } // else: a reconnect is already under way; this call waits for its welcome
    return this.connectPromise;
  }

  /** closes for good: no reconnect; waiting commands reject */
  close(): void {
    this.closedByUser = true;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.dropSocket();
    this.failPending(new ConnectionLostError("closed"));
    this.connectWaiter?.reject(new ConnectionLostError("closed"));
    this.connectWaiter = null;
    this.connectPromise = null;
    this.setStatus("closed");
  }

  private setStatus(s: ConnectionStatus): void {
    if (this.status === s) return;
    this.status = s;
    for (const cb of this.statusCbs) cb(s);
  }

  private openSocket(): void {
    const sock = this.o.socket(wsUrl(this.baseUrl as string, "/ws"));
    this.sock = sock;
    this.sockWelcomed = false;
    this.lastSeq = null;
    this.awaitingState = false;
    sock.onopen = () => {
      if (this.sock !== sock) return;
      this.lastRx = this.o.now();
      this.hello().catch((e) => this.helloFailed(e));
    };
    sock.onmessage = (ev) => {
      if (this.sock !== sock) return;
      this.lastRx = this.o.now();
      this.onRaw(ev.data);
    };
    sock.onclose = (ev) => {
      if (this.sock !== sock) return;
      this.lost(closeCode(ev));
    };
    sock.onerror = () => {};
  }

  private helloFailed(e: unknown): void {
    if (e instanceof ServerError) {
      // the server refuses us (for example version_unsupported): retrying would not change that
      const w = this.connectWaiter;
      this.close();
      w?.reject(e);
      for (const cb of this.errorCbs) cb(e);
    }
    // a lost connection is handled by the close path
    else if (e instanceof RequestTimeoutError) this.lost();
  }

  private dropSocket(): void {
    const sock = this.sock;
    this.sock = null;
    this.sockWelcomed = false;
    if (this.pingTimer) clearInterval(this.pingTimer);
    this.pingTimer = null;
    if (sock) {
      sock.onopen = sock.onmessage = sock.onclose = sock.onerror = null;
      try {
        sock.close();
      } catch {
        // already closed
      }
    }
  }

  /** the socket is gone (closed by the network, or dead by silence); code 4001 means the seat was freed */
  private lost(code: number | null = null): void {
    this.dropSocket();
    this.failPending(new ConnectionLostError());
    this.clock = [];
    this.lastRtt = null;
    if (this.closedByUser) return;
    if (code === RELEASED_CLOSE) {
      this.released();
      return;
    }
    this.setStatus(this.everWelcomed ? "reconnecting" : "connecting");
    const delay = Math.min(this.o.backoffMaxMs, this.o.backoffBaseMs * 2 ** this.attempt);
    this.attempt++;
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null;
      if (!this.closedByUser) this.openSocket();
    }, delay);
  }

  /** the engineer freed this phone's seat: stop for good; the phone picks its name again (no rejoin, no stored token) */
  private released(): void {
    this.closedByUser = true;
    this.joinedId = null;
    this.o.storage?.removeItem(TOKEN_KEY);
    this.o.storage?.removeItem(TOKEN_MUSICIAN_KEY);
    // the seat is not this phone's any more: the Join screen must not pick the name for it
    if (this.welcome) this.welcome = { ...this.welcome, musician_id: null };
    this.connectWaiter?.reject(new ConnectionLostError("released"));
    this.connectWaiter = null;
    this.connectPromise = null;
    this.setStatus("released");
  }

  private failPending(e: unknown): void {
    for (const p of this.pending.values()) {
      clearTimeout(p.timer);
      p.reject(e);
    }
    this.pending.clear();
  }

  // ---- sending ----

  private rawSend(msg: object): void {
    const sock = this.sock;
    if (!sock || sock.readyState !== OPEN) throw new ConnectionLostError();
    sock.send(JSON.stringify({ v: PROTOCOL_VERSION, ...msg }));
  }

  private track<T>(type: string, send: (id: number) => void, hello = false, timeoutMs = this.o.requestTimeoutMs): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new RequestTimeoutError(type));
      }, timeoutMs);
      this.pending.set(id, { resolve: resolve as (m: never) => void, reject, timer, hello });
      try {
        send(id);
      } catch (e) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(e);
      }
    });
  }

  /** a command: resolves with the ok reply, rejects with ServerError (error reply), ConnectionLostError or RequestTimeoutError */
  request<T extends ClientMsgType>(type: T, fields: Fields<T>, timeoutMs?: number): Promise<OkMsg> {
    if (!this.isOpen) return Promise.reject(new ConnectionLostError());
    return this.track<OkMsg>(type, (id) => this.rawSend({ type, id, ...fields }), false, timeoutMs);
  }

  /** a message with no reply to wait for (the 1 s stats) */
  send<T extends ClientMsgType>(type: T, fields: Fields<T>): void {
    this.rawSend({ type, ...fields });
  }

  /** asks the server for a fresh welcome (the musicians list changes while a phone waits on the Join screen) */
  refreshWelcome(): Promise<WelcomeMsg> {
    return this.hello();
  }

  private hello(): Promise<WelcomeMsg> {
    const token = this.readToken();
    return this.track<WelcomeMsg>(
      "hello",
      (id) => this.rawSend({ type: "hello", id, client: { app: this.o.app, version: this.o.version, ua: this.o.ua }, token }),
      true,
    );
  }

  // ---- token ----

  private readToken(): string | null {
    return this.o.storage?.getItem(TOKEN_KEY) ?? null;
  }
  private storeToken(token: string, musicianId: string | null): void {
    this.o.storage?.setItem(TOKEN_KEY, token);
    if (musicianId) this.o.storage?.setItem(TOKEN_MUSICIAN_KEY, musicianId);
  }

  /** the band password typed once on this phone; join sends it (the server asks for it without a valid token) */
  getBandPassword(): string | null {
    return this.o.storage?.getItem(PASSWORD_KEY) ?? null;
  }
  setBandPassword(password: string): void {
    this.o.storage?.setItem(PASSWORD_KEY, password);
  }

  /** claims a musician entry; sends the stored token when it belongs to this musician (a take-over of our own seat) */
  async join(musicianId: string): Promise<void> {
    if (this.joinedId === musicianId && this.welcome?.musician_id === musicianId) return;
    const mine = this.o.storage?.getItem(TOKEN_MUSICIAN_KEY) === musicianId;
    const token = mine ? this.readToken() : null;
    const password = this.getBandPassword();
    const r = await this.request("join", { musician_id: musicianId, token, ...(password ? { password } : {}) });
    if (typeof r.token === "string") this.storeToken(r.token, musicianId);
    this.joinedId = musicianId;
  }

  /** gives the seat back at once (`leave`, CORE-API 5.1); the socket stays open and the stored token stays, so
   * picking the name again joins without the band password */
  async leave(): Promise<void> {
    await this.request("leave", {});
    this.joinedId = null;
  }

  /** gains a role; the returned token (it carries the role) replaces the stored one, then hello refreshes the welcome */
  async pin(role: "leader" | "engineer", pin: string): Promise<WelcomeMsg> {
    const r = await this.request("pin", { role, pin });
    if (typeof r.token !== "string") throw new ProtocolError("pin reply has no token");
    this.storeToken(r.token, this.joinedId);
    return this.hello();
  }

  async audioTicket(): Promise<string> {
    const r = await this.request("audio.ticket", {});
    if (typeof r.ticket !== "string") throw new ProtocolError("audio.ticket reply has no ticket");
    return r.ticket;
  }

  /** `rtc.offer` (CORE-API 5.1, 11 2026-11-28): this phone's SDP in, the server's answer out */
  async rtcOffer(sdp: string): Promise<string> {
    const r = await this.request("rtc.offer", { sdp });
    if (typeof r.sdp !== "string") throw new ProtocolError("rtc.offer reply has no sdp");
    return r.sdp;
  }

  // ---- receiving ----

  private onRaw(data: unknown): void {
    let m: { type?: unknown; [k: string]: unknown };
    try {
      m = JSON.parse(String(data));
    } catch (e) {
      for (const cb of this.errorCbs) cb(new ProtocolError(`server sent bad JSON: ${String(e)}`));
      return;
    }
    if (typeof m !== "object" || m === null || typeof m.type !== "string") {
      for (const cb of this.errorCbs) cb(new ProtocolError("server message has no type"));
      return;
    }
    switch (m.type) {
      case "ok": {
        const p = this.take(m.re as number);
        p?.resolve(m as never);
        return;
      }
      case "error": {
        const err = new ServerError(m as unknown as ErrorMsg);
        const p = typeof m.re === "number" ? this.take(m.re) : undefined;
        if (p) p.reject(err);
        else for (const cb of this.errorCbs) cb(err);
        return;
      }
      case "welcome":
        this.onWelcome(m as unknown as WelcomeMsg);
        break;
      case "pong":
        this.onPong(m as unknown as { t_client: number; t_server_us: number });
        break;
      case "state": {
        const { v: _v, type: _t, ...rest } = m;
        this.state = rest as unknown as CoreState;
        this.awaitingState = false;
        this.emitState();
        break;
      }
      case "delta":
        this.onDelta(m as unknown as { seq: number; changes: DeltaChange[] });
        break;
      case "transport": {
        const { v: _v, type: _t, ...rest } = m;
        if (this.state) {
          this.state = { ...this.state, transport: rest as never };
          this.emitState();
        }
        break;
      }
    }
    for (const cb of this.msgCbs) cb(m as { type: string });
  }

  private take(id: number): Pending | undefined {
    const p = this.pending.get(id);
    if (p) {
      clearTimeout(p.timer);
      this.pending.delete(id);
    }
    return p;
  }

  private emitState(): void {
    if (this.state) for (const cb of this.stateCbs) cb(this.state);
  }

  private onWelcome(w: WelcomeMsg): void {
    this.welcome = w;
    for (const [id, p] of [...this.pending]) {
      if (p.hello) {
        clearTimeout(p.timer);
        this.pending.delete(id);
        p.resolve(w as never);
      }
    }
    const first = !this.sockWelcomed;
    this.sockWelcomed = true;
    this.everWelcomed = true;
    this.attempt = 0;
    this.setStatus("open");
    if (first) {
      this.startPing();
      // a token the server no longer knows: the seat must be claimed again
      if (this.joinedId && w.musician_id !== this.joinedId) {
        const id = this.joinedId;
        this.joinedId = null;
        this.join(id).catch((e) => {
          for (const cb of this.errorCbs) cb(e);
        });
      }
    }
    const waiter = this.connectWaiter;
    this.connectWaiter = null;
    this.connectPromise = null;
    waiter?.resolve(w);
  }

  private onDelta(d: { seq: number; changes: DeltaChange[] }): void {
    const gap = this.lastSeq !== null && d.seq !== this.lastSeq + 1;
    this.lastSeq = d.seq;
    if (gap) {
      // a lost delta: our state is stale until the fresh state that hello brings
      this.awaitingState = true;
      this.hello().catch((e) => this.helloFailed(e));
      return;
    }
    if (this.awaitingState || !this.state) return;
    let s: unknown = this.state;
    for (const c of d.changes) s = setPath(s, c.path, c.value);
    this.state = s as CoreState;
    this.emitState();
  }

  // ---- ping and clock ----

  private startPing(): void {
    if (this.pingTimer) clearInterval(this.pingTimer);
    const tick = () => {
      if (this.o.now() - this.lastRx > this.o.deadAfterMs) {
        // half-open socket: nothing came back; do not wait for the browser to notice
        this.lost();
        return;
      }
      try {
        // whole milliseconds: an engine from before the UI fix wave refuses a fraction (and then drops the socket after 6 s)
        this.rawSend({ type: "ping", t_client: Math.round(this.o.now()) });
      } catch {
        // the close path handles a socket that is not open
      }
    };
    tick();
    this.pingTimer = setInterval(tick, this.o.pingMs);
  }

  private onPong(p: { t_client: number; t_server_us: number }): void {
    const rtt = this.o.now() - p.t_client;
    if (!(rtt >= 0)) return;
    this.lastRtt = rtt;
    this.clock.push({ rtt, offsetUs: p.t_server_us - (p.t_client + rtt / 2) * 1000 });
    if (this.clock.length > CLOCK_WINDOW) this.clock.shift();
  }
}
