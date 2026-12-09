// Shared types of the browser core: the Core handle the phone and desk UIs use (live or mock).

import type { DeskApi, LeaderApi, MixApi, Player } from "./api";
import type {
  AlertMsg, EngineerMeters, EngineerState, MessageSeenPush, PhoneMeters, PhoneMessage, PhoneState, PhoneStats, Role, WelcomeMsg,
} from "./protocol";

export type { EngineerMeters, MessageSeenPush, PhoneMeters, PhoneMessage };

export type ConnectionStatus = "closed" | "connecting" | "open" | "reconnecting" | "released";

/** the `state` message without its envelope; an engineer's state carries the extra fields */
export type CoreState = PhoneState & Partial<Omit<EngineerState, keyof PhoneState>>;

export type Meters = EngineerMeters | PhoneMeters;

export interface Core {
  readonly mock: boolean;
  readonly mix: MixApi;
  readonly leader: LeaderApi;
  readonly desk: DeskApi;
  /** unlock() must be the first call inside the user's tap (iOS creates the AudioContext there); then join, then start() */
  readonly player: Player & { unlock(): void };
  /** /ws hello; resolves with the welcome. The desk uses this alone; the phone calls join or player.connect. */
  open(baseUrl?: string): Promise<WelcomeMsg>;
  /** the band password remembered on this phone (null before it was typed) */
  getBandPassword(): string | null;
  setBandPassword(password: string): void;
  /** claims a free musician entry (stores the token); rejects with busy while the seat is held */
  join(musicianId: string): Promise<void>;
  /** gives the seat back at once (`leave`); the token stays, so joining again needs no band password */
  leave(): Promise<void>;
  /** gains the leader or engineer role; resolves with the fresh welcome (its `role`) */
  pin(role: "leader" | "engineer", pin: string): Promise<WelcomeMsg>;
  /** asks the server for a fresh welcome (the musicians list) and resolves with it */
  refreshWelcome(): Promise<WelcomeMsg>;
  getWelcome(): WelcomeMsg | null;
  getRole(): Role | null;
  getState(): CoreState | null;
  onState(cb: (s: CoreState) => void): () => void;
  onAlert(cb: (a: AlertMsg) => void): () => void;
  onMeters(cb: (m: Meters) => void): () => void;
  /** message.seen: this phone has shown the message (the socket that sent it hears back with `message_seen`) */
  messageSeen(messageId: string): Promise<void>;
  /** the `message` push: a message to show over the top of this phone's screen for 5 s */
  onMessage(cb: (m: PhoneMessage) => void): () => void;
  /** the `message_seen` push: a phone has shown the message this socket sent */
  onMessageSeen(cb: (m: MessageSeenPush) => void): () => void;
  /** engineer: the per-phone stats push */
  onPhoneStats(cb: (phones: PhoneStats[]) => void): () => void;
  onConnection(cb: (s: ConnectionStatus) => void): () => void;
  getConnection(): ConnectionStatus;
  close(): void;
}
