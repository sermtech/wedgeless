// The browser core handle: createCore() gives the phone and desk UIs one Core, live over /ws or (with ?mock=1)
// the in-memory mock server. One /ws per page: Player, MixApi, LeaderApi and DeskApi share it.

import { createAudioOutput } from "./audio-output";
import { createWsDeskApi, createWsLeaderApi, createWsMixApi } from "./api-impl";
import { createMockCore } from "./mock";
import { createWsPlayer } from "./player";
import type { MessageSeenPush, PhoneMessage, PhoneStats } from "./protocol";
import type { Core, Meters } from "./types";
import { WsClient, type WsClientOptions } from "./ws-client";

export interface CreateCoreOptions {
  /** force mock (true) or live (false); default: the page's ?mock=1 */
  mock?: boolean;
  app?: "phone" | "desk";
  version?: string;
  client?: Partial<WsClientOptions>;
}

export function isMockRequested(): boolean {
  return new URLSearchParams(globalThis.location?.search ?? "").get("mock") === "1";
}

export function createCore(opts: CreateCoreOptions = {}): Core {
  if (opts.mock ?? isMockRequested()) return createMockCore();
  const client = new WsClient({ app: opts.app ?? "phone", version: opts.version ?? "0.1.0", ...opts.client });
  const player = createWsPlayer({ client, createOutput: (m) => createAudioOutput(m) });
  return {
    mock: false,
    mix: createWsMixApi(client),
    leader: createWsLeaderApi(client),
    desk: createWsDeskApi(client),
    player,
    open: (baseUrl = "") => client.connect(baseUrl),
    getBandPassword: () => client.getBandPassword(),
    setBandPassword: (p) => client.setBandPassword(p),
    join: (id) => client.join(id),
    leave: () => client.leave(),
    pin: (role, pin) => client.pin(role, pin),
    refreshWelcome: () => client.refreshWelcome(),
    getWelcome: () => client.getWelcome(),
    getRole: () => client.getRole(),
    getState: () => client.getState(),
    onState: (cb) => client.onState(cb),
    onAlert: (cb) => client.onAlert(cb),
    onMeters: (cb) =>
      client.onMessage((m) => {
        if (m.type === "meters") cb(m as unknown as Meters);
      }),
    onPhoneStats: (cb) =>
      client.onMessage((m) => {
        if (m.type === "stats" && Array.isArray((m as { phones?: unknown }).phones)) cb((m as unknown as { phones: PhoneStats[] }).phones);
      }),
    messageSeen: async (messageId) => {
      await client.request("message.seen", { message_id: messageId });
    },
    onMessage: (cb) =>
      client.onMessage((m) => {
        if (m.type === "message") cb(m as unknown as PhoneMessage);
      }),
    onMessageSeen: (cb) =>
      client.onMessage((m) => {
        if (m.type === "message_seen") cb(m as unknown as MessageSeenPush);
      }),
    onConnection: (cb) => client.onStatus(cb),
    getConnection: () => client.getStatus(),
    close: () => {
      player.stop();
      client.close();
    },
  };
}

