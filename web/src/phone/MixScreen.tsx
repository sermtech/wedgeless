import { useEffect, useRef, useState } from "react";
import type { AudioTransport, BufferMode, Mix } from "../core/protocol";
import { AUDIO_PATH_KEY, readAudioPath } from "../core/player";
import { Fader, Icon, Meter, Note, SampleTag, Sheet, sendPos, useMix, usePlayerState, usePlayerStats, useNote, useRecentGlitches, useSession, useView, volumeWords, words } from "./ui";
import type { PhoneSession, SourceInfo } from "./session";
import { errorText } from "./session";
import { WaveStrip } from "./WaveStrip";

// the order a musician looks for things: the click, the band by kind, then the tracks and effects
const ROLES: { id: string; name: string; hue: number; icon: string }[] = [
  { id: "click", name: "Click and guide", hue: 95, icon: "click" },
  { id: "vocals", name: "Vocals", hue: 350, icon: "vocals" }, { id: "drums", name: "Drums", hue: 25, icon: "drums" },
  { id: "bass", name: "Bass", hue: 255, icon: "bass" }, { id: "guitar", name: "Guitars", hue: 150, icon: "guitar" },
  { id: "keys", name: "Keys", hue: 305, icon: "keys" }, { id: "tracks", name: "Tracks", hue: 200, icon: "tracks" },
  { id: "fx", name: "Reverb and delay", hue: 235, icon: "fx" }, { id: "other", name: "Other", hue: 245, icon: "spk" },
];
const ROLE_ALIAS: Record<string, string> = { percussion: "drums", guide: "click", group: "tracks", speech: "vocals", talkback: "other" };
const roleColor = (hue: number) => "oklch(0.78 0.11 " + hue + ")";
/** the transport's state in the words a musician reads (the strip on every phone) */
const STATE_WORD: Record<string, string> = {
  stopped: "Stopped", count_in: "Counting in", playing: "Playing", looping: "Looping", vamping: "Vamping",
};
const HOLD_MS = 700;
/** compact list: one short row per sound on the phone's "Everything in your mix" list */
const COMPACT_KEY = "wedgeless.compact_mix";
/** the stored choice wins; with none, the first visit is roomy (the names are read once) and every later one compact */
const readCompact = (first: boolean) => {
  const kept = globalThis.localStorage?.getItem(COMPACT_KEY);
  return kept === "1" || (kept !== "0" && !first);
};
const COACH_KEY = "wedgeless.coach_mix";
/** whether this is the phone's first visit to the mix, asked once per session: a visit keeps the look it started with
 * (the mix screen is built again each time a leader comes back from the Leader tab) */
const firstVisit = new WeakMap<object, boolean>();
const pos = sendPos;
const fmtDb = (db: number | null) => (db === null ? "off" : db.toFixed(1) + " dB");

export type WakeState = "on" | "off" | "unsupported";
function useWakeLock(): WakeState {
  const [w, setW] = useState<WakeState>("off");
  useEffect(() => {
    if (!navigator.wakeLock) { setW("on"); return; } // the player keeps the screen on with a silent video instead
    let sentinel: WakeLockSentinel | null = null;
    let gone = false;
    navigator.wakeLock.request("screen").then((s) => {
      if (gone) { void s.release(); return; }
      sentinel = s;
      setW("on");
      s.addEventListener("release", () => setW("off"));
    }, () => setW("off"));
    return () => { gone = true; void sentinel?.release(); };
  }, []);
  return w;
}

/** mean level of some sources as a 0..1 position (muted or off count as silent) */
function groupPos(mix: Mix, ids: string[]): number {
  if (!ids.length) return 0;
  return ids.reduce((a, id) => { const s = mix.sends[id]; return a + (!s || s.mute ? 0 : pos(s.db)); }, 0) / ids.length;
}

/** Me against the band, as one bar: the apricot part is my own sound's share, so More me is seen to move it */
function Balance({ meP, bandP, none }: { meP: number; bandP: number; /** no sound is marked as mine yet */ none: boolean }) {
  const meWord = none ? "Not chosen" : words(meP);
  const bandWord = words(bandP);
  const share = none || meP + bandP <= 0 ? 0 : meP / (meP + bandP);
  return (
    <div className="bal">
      <div className="balside me" role="img" aria-label={"Me: " + meWord}><b>Me</b><span>{meWord}</span></div>
      <div className="balside band" role="img" aria-label={"Band: " + bandWord}><span>{bandWord}</span><b>Band</b></div>
      <div className="baltrack" aria-hidden="true"><i style={{ transform: "scaleX(" + share.toFixed(3) + ")" }} /><em style={{ transform: "translateX(" + (share * 100).toFixed(1) + "%)" }} /></div>
    </div>
  );
}

/** the two helping lines a musician reads on the first visit only (how a level moves, what More me does): they stand in
 * the flow for that whole visit, so nothing moves under a finger when they would go */
function useCoach(): boolean {
  const s = useSession();
  const [show] = useState(() => {
    let first = firstVisit.get(s);
    if (first === undefined) {
      try { first = globalThis.localStorage?.getItem(COACH_KEY) !== "1"; } catch { first = false; }
      firstVisit.set(s, first);
    }
    return first;
  });
  useEffect(() => { try { globalThis.localStorage?.setItem(COACH_KEY, "1"); } catch { /* private mode: it shows again next time */ } }, []);
  return show;
}

function Channel({ src, mix, locked, onNote, hue }: { src: SourceInfo; mix: Mix; locked: boolean; onNote: (p: Promise<unknown>) => void; hue: number }) {
  const s = useSession();
  const v = useView();
  const [open, setOpen] = useState(false);
  const send = mix.sends[src.id] ?? { db: null, mute: false, pan: 0 };
  const isMe = mix.me.includes(src.id);
  return (
    <div className={"crow" + (open ? " open" : "") + (send.mute ? " mutedrow" : "")}>
      <div className="c1">
        <button className="nm" aria-expanded={open} onClick={() => setOpen(!open)}>
          <b><span className="cn" title={src.name}>{src.name}</span>{isMe && <span className="metag">ME</span>}</b>
          <span>{send.mute ? "Muted" : words(pos(send.db))}</span>
        </button>
        <button className="mute act" aria-pressed={send.mute} aria-label={"Mute " + src.name} aria-disabled={locked || undefined}
          onClick={() => { if (!locked) onNote(s.mix.setMute(src.id, !send.mute)); }}>
          <Icon n={send.mute ? "mute" : "spk"} />
        </button>
      </div>
      <div className="clev">
        <Fader label={src.name + " level"} value={send.db} min={-60} max={10} color={roleColor(hue)} disabled={locked}
          onChange={(db) => onNote(s.mix.setSend(src.id, db))} />
        <Meter pick={(m) => m.sources[src.id]} color={roleColor(hue)} />
      </div>
      {open && (
        <div className="det">
          <button className="srow" role="switch" aria-checked={isMe} aria-label="This is me" aria-disabled={locked || undefined}
            onClick={() => { if (!locked) onNote(s.mix.setMe(isMe ? mix.me.filter((id) => id !== src.id) : [...mix.me, src.id])); }}>
            <span><b>This is me</b><span className="d">More me raises this sound.</span></span><span className="sw" />
          </button>
          <p className="detline">Level {fmtDb(send.db)}<SampleTag show={v.sample} /> · {src.stereo ? "Stereo" : "Mono"}</p>
        </div>
      )}
    </div>
  );
}

function Group({ role, sources, mix, locked, onNote }: { role: (typeof ROLES)[number]; sources: SourceInfo[]; mix: Mix; locked: boolean; onNote: (p: Promise<unknown>) => void }) {
  const [shut, setShut] = useState(false);
  return (
    <section className={"group" + (shut ? " shut" : "")} aria-label={role.name} data-jump={role.id} style={{ "--c": roleColor(role.hue) } as React.CSSProperties}>
      <button className="ghead" aria-expanded={!shut} onClick={() => setShut(!shut)}>
        <span className="rico" style={{ color: roleColor(role.hue) }}><Icon n={role.icon} /></span>
        <b>{role.name}</b><small>{sources.length === 1 ? "1 sound" : sources.length + " sounds"}</small><span className="chev"><Icon n="chev" /></span>
      </button>
      {!shut && <div className="gbody">{sources.map((x) => <Channel key={x.id} src={x} mix={mix} locked={locked} onNote={onNote} hue={role.hue} />)}</div>}
    </section>
  );
}

function ConnectionSheet({ onClose, wake, onSettings }: { onClose: () => void; wake: WakeState; onSettings: () => void }) {
  const s = useSession();
  const st = usePlayerStats();
  const v = useView();
  const row = (k: string, val: string) => <div className="srow"><b>{k}</b><span className="val">{val}<SampleTag show={v.sample} /></span></div>;
  // "Fast, running (playback)": the audio path, then what the browser's audio is doing
  const drops = st ? st.underruns + st.lost : 0;
  const audio = [st?.audio_path === "fast" ? "Fast" : st?.audio_path === "basic" ? "Basic" : null, s.player.audioState?.() ?? null].filter(Boolean).join(", ");
  return (
    <Sheet title="Connection" onClose={onClose}>
      {st ? (
        <>
          {/* one calm sentence, and the one thing to do about it */}
          <p className="lead">{drops > 0 ? "The sound has dropped out " + drops + (drops === 1 ? " time" : " times") + ". If it keeps happening, choose Safer."
            : st.webrtc_failed ? "The test path did not hold, so this phone went back to the normal one. You do not need to do anything."
            : "The sound reaches this phone without gaps."}</p>
          {drops > 0 && <button className="btn alt" onClick={onSettings}>Open Settings</button>}
          {wake !== "on" && <p className="warnnote">The screen may lock and the sound may stop with it. Turn off auto-lock on this phone while you play.</p>}
          <h3 className="sec">Numbers for the engineer</h3>
          {row("Delay to your ears", st.latency_ms === null ? "not measured" : st.latency_ms.toFixed(0) + " ms")}
          {row("Buffer", st.buffer_ms.toFixed(0) + " ms (aims for " + st.target_ms.toFixed(0) + " ms)")}
          {row("Dropouts", String(st.underruns + st.lost))}
          {row("Round trip", st.rtt_ms.toFixed(0) + " ms")}
          {row("Path", st.transport === "webrtc" ? "WebRTC" : st.webrtc_failed ? "WebSocket (this phone went back to the normal path)" : "WebSocket")}
          {audio && row("Audio", audio)}
          {st.audio_path === "basic" && <p className="hint">Basic audio runs on pages opened without the certificate. It works everywhere and adds a few ms.</p>}
        </>
      ) : <p className="lead">Waiting for the first sound. The numbers show up as soon as it plays.</p>}
    </Sheet>
  );
}

const BUFFERS: { id: BufferMode; name: string; text: string }[] = [
  { id: "safer", name: "Safer", text: "Fewer crackles, a little more delay. Try this if you hear crackles." },
  { id: "balanced", name: "Balanced", text: "A good start for most phones." },
  { id: "faster", name: "Faster", text: "Least delay. You may hear crackles if the Wi-Fi is busy." },
];

function SettingsSheet({ mix, wake, onClose, onStop }: { mix: Mix; wake: WakeState; onClose: () => void; onStop: () => void }) {
  const s = useSession();
  const v = useView();
  const cur = BUFFERS.find((b) => b.id === mix.buffer);
  // the path the audio comes over (CORE-API 11, 2026-11-28): saved on this phone, and started again at once
  const [path, setPath] = useState<AudioTransport>(() => s.player.audioPath?.() ?? readAudioPath());
  const choosePath = (p: AudioTransport) => {
    setPath(p);
    globalThis.localStorage?.setItem(AUDIO_PATH_KEY, p);
    s.player.setAudioPath?.(p);
  };
  return (
    <Sheet title="Settings" onClose={onClose}>
      <h3 className="sec">Delay</h3>
      <div className="seg" role="radiogroup" aria-label="Safer to Faster">
        {BUFFERS.map((b) => (
          <button key={b.id} role="radio" aria-checked={mix.buffer === b.id} onClick={() => s.player.setBuffer(b.id)}>{b.name}</button>
        ))}
      </div>
      <p>{cur?.text}</p>
      <h3 className="sec">Tone</h3>
      <div className="seg" role="radiogroup" aria-label="Tone">
        {(["warmer", "natural", "brighter"] as const).map((t) => (
          <button key={t} role="radio" aria-checked={mix.tone === t} onClick={() => { void s.mix.setTone(t); }}>{t[0].toUpperCase() + t.slice(1)}</button>
        ))}
      </div>
      <div className="srow"><span><b>Wired headphones</b><span className="d">Bluetooth adds 100 to 200 ms of delay. Plug in a cable.</span></span></div>
      <div className="srow"><span><b>Screen stays on</b><span className="d">{wake === "on" ? "On." : wake === "off" ? "The screen may lock. Turn off auto-lock for this phone." : "This browser cannot keep the screen on. Turn off auto-lock."}</span></span></div>
      <div className="srow"><span><b>Safe limit</b><span className="d">Set by the engineer. The sound never goes above it.</span></span><span className="val">{mix.ceiling_db} dB<SampleTag show={v.sample} /></span></div>
      <h3 className="sec">Audio path <small>leave it unless the engineer asks</small></h3>
      <div className="seg" role="radiogroup" aria-label="Audio path">
        <button role="radio" aria-checked={path === "websocket"} onClick={() => choosePath("websocket")}>WebSocket</button>
        <button role="radio" aria-checked={path === "webrtc"} onClick={() => choosePath("webrtc")}>WebRTC (test)</button>
      </div>
      <p>{path === "webrtc" ? "A test path: the sound comes over WebRTC. If it cannot connect, or the sound stops coming over it, this phone uses WebSocket and says so on the Connection sheet." : "WebSocket is the usual path. It works everywhere."}</p>
      <button className="btn alt stop" onClick={onStop}>Stop listening</button>
    </Sheet>
  );
}

export function PinSheet({ onClose }: { onClose: () => void }) {
  const s = useSession();
  const [pin, setPin] = useState("");
  const [err, setErr] = useState<string | null>(null);
  return (
    <Sheet title="Leader PIN" onClose={onClose}>
      <form onSubmit={(e) => { e.preventDefault(); s.enterLeaderPin(pin).then(onClose, (x: unknown) => setErr(errorText(x))); }}>
        <label className="f" htmlFor="pin">PIN from the engineer</label>
        <input id="pin" className="txt" type="password" inputMode="numeric" autoComplete="off" value={pin} aria-invalid={!!err || undefined}
          onChange={(e) => { setPin(e.target.value); setErr(null); }} />
        {err && <p className="err" role="alert">{err}</p>}
        <button className="btn" type="submit">Unlock leader controls</button>
      </form>
    </Sheet>
  );
}

/**
 * "Stop listening" (CORE-API 5.1 `leave`): the seat goes back to the server first, so the desk stops counting this
 * phone as listening, then the sound stops and the Join screen comes back. A server that cannot be reached still
 * returns to it (the seat then frees itself when its socket times out).
 */
function stopListening(s: PhoneSession) {
  void s.leave().catch(() => {}).then(() => s.player.stop());
}

export function MixScreen() {
  const s = useSession();
  const v = useView();
  const mix = useMix();
  const stats = usePlayerStats();
  const wake = useWakeLock();
  const [locked, setLocked] = useState(false);
  const coach = useCoach();
  const [compact, setCompact] = useState(() => readCompact(coach));
  const toggleCompact = () => {
    const on = !compact;
    setCompact(on);
    globalThis.localStorage?.setItem(COMPACT_KEY, on ? "1" : "0");
  };
  const [sheet, setSheet] = useState<"none" | "settings" | "conn" | "pin">("none");
  const scrollRef = useRef<HTMLDivElement>(null);
  const { note, run } = useNote();
  const hold = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [holding, setHolding] = useState(false);
  const cancelHold = () => { if (hold.current) clearTimeout(hold.current); hold.current = null; setHolding(false); };
  const startHold = () => {
    if (hold.current) return;
    setHolding(true);
    hold.current = setTimeout(() => { hold.current = null; setHolding(false); setLocked(false); }, HOLD_MS);
  };
  useEffect(() => () => { if (hold.current) clearTimeout(hold.current); }, []);

  const meIds = mix.me.filter((id) => id in mix.sends);
  const bandIds = Object.keys(mix.sends).filter((id) => !mix.me.includes(id));
  const meP = groupPos(mix, meIds);
  const bandP = groupPos(mix, bandIds);
  const known = new Map(v.sources.map((x) => [x.id, x]));
  // one fixed order (the view's list): rows that move around make the browser drop a finger that is on a fader
  const all: SourceInfo[] = [...v.sources.filter((x) => x.id in mix.sends), ...Object.keys(mix.sends).filter((id) => !known.has(id)).sort().map((id) => ({ id, name: id, role: "other", stereo: false }))];
  const roleOf = (x: SourceInfo) => {
    const r = ROLE_ALIAS[x.role] ?? x.role;
    return ROLES.some((k) => k.id === r) ? r : "other";
  };

  // the groups this musician's mix shows, in the list's order: one region each, and one jump button each
  const groups = ROLES.map((r) => ({ role: r, list: all.filter((x) => roleOf(x) === r.id) })).filter((g) => g.list.length > 0);
  /** one tap: the region's heading comes to the top of the list (the jump row lives in the dock, under the thumb) */
  const jumpTo = (id: string) => {
    const box = scrollRef.current;
    const region = box?.querySelector<HTMLElement>('[data-jump="' + id + '"]');
    if (!box || !region) return;
    const above = region.getBoundingClientRect().top - box.getBoundingClientRect().top;
    box.scrollTop = Math.max(0, box.scrollTop + above);
  };

  const glitches = useRecentGlitches(stats);
  const pstate = usePlayerState();
  // while the sound is away the last numbers say nothing: the chip names the state instead
  const away = pstate === "reconnecting" ? "Reconnecting" : pstate === "server_lost" ? "No connection" : null;
  const healthWord = away ?? (!stats ? "Waiting" : glitches > 0 ? "A few glitches" : (stats.latency_ms ?? 0) > 60 ? "Okay" : "Good");
  const delay = !away && stats && stats.latency_ms !== null ? stats.latency_ms.toFixed(0) + " ms" : "";
  const name = v.musician?.name ?? "Me";
  const faded = v.ears_faded;
  const fadingIn = (v.fading_in || stats?.fading_in) && !faded && !away;
  const notice: { text: string; word: string; alert?: boolean } | null =
    !v.device.ok ? { text: "Audio problem on the server" + (v.device.reason ? ": " + v.device.reason : "") + ".", word: "No sound", alert: true }
    : pstate === "reconnecting" ? { text: "Reconnecting: no sound from the server", word: "No sound" }
    : faded ? { text: "The engineer has faded everyone's sound. It comes back when the engineer brings it back.", word: "Faded" }
    : fadingIn ? { text: "Sound is fading in.", word: "Fading in" } : null;
  // the song strip above Me and Band: what plays now, and where, in plain words
  const t = v.transport;
  const nowSongId = t.song_id ?? v.setlist.items[v.setlist.index ?? -1]?.song_id ?? null;
  const nowSong = nowSongId ? v.songs[nowSongId] : undefined;
  const nowSection = t.section_id ? nowSong?.sections.find((x) => x.id === t.section_id)?.label : null;
  const nowWords = (t.waiting ? "Loading" : STATE_WORD[t.state] ?? t.state) + (nowSection ? " - " + nowSection : "");

  return (
    <div className={"screen on mix" + (locked ? " locked" : "")}>
      <div className="mtop">
        {/* who listens and how the sound gets here, as one button: it opens the connection sheet */}
        {/* "chip" is the name the E2E stories know this button by */}
        <button className={"who chip" + (glitches > 0 || away ? " warn" : " good")} onClick={() => setSheet("conn")}>
          <b className={name.length > 16 ? "long" : undefined}>{name}</b>
          {/* the screen staying on is said only when it may not */}
          <span className="chipline"><span className="cdot" /><span className="hw">{healthWord}</span>
            {wake !== "on" && <em title="The screen may lock"><Icon n="sun" /><span className="sr">The screen may lock</span></em>}{delay && <small>{delay}</small>}</span>
        </button>
        {v.musician?.role === "leader" && !v.isLeader && (
          <button className="iconbtn word act" aria-label="Leader controls" aria-disabled={locked || undefined}
            onClick={() => { if (!locked) setSheet("pin"); }}><Icon n="leader" /><span>Leader</span></button>
        )}
        {locked ? (
          <button className={"iconbtn lockbtn" + (holding ? " hold" : "")} aria-label="Hold to unlock" aria-pressed={true}
            onPointerDown={startHold} onPointerUp={cancelHold} onPointerLeave={cancelHold} onPointerCancel={cancelHold}
            onKeyDown={(e) => { if ((e.key === "Enter" || e.key === " ") && !e.repeat) startHold(); }} onKeyUp={cancelHold}>
            <span className="ring" /><Icon n="lock" />
          </button>
        ) : (
          <button className="iconbtn lockbtn" aria-label="Lock the screen" aria-pressed={false} onClick={() => setLocked(true)}><Icon n="unlock" /></button>
        )}
        <button className="iconbtn act" aria-label="Settings" aria-disabled={locked || undefined} onClick={() => { if (!locked) setSheet("settings"); }}><Icon n="sliders" /></button>
      </div>
      <div className="mbody">
        {/* over the top of the list, which cannot be touched now: it moves nothing */}
        {locked && <div className="lockstrip" role="status"><Icon n="lock" /><span>Screen locked. Hold the lock button to unlock.</span></div>}
        <div className="scroll" ref={scrollRef}>
          <div className="mcols">
            <div className="mcol-a">
              <div className="card nwcard" data-testid="mix-wave">
                <span className="sr">Now playing</span>
                {nowSong ? (
                  <>
                    <p className="nwrow"><b className="nwt">{nowSong.title}</b><span className={"nwstate " + t.state}>{nowWords}</span></p>
                    <WaveStrip readOnly />
                  </>
                ) : (
                  <p className="nwrow"><span className="nwnone">No song loaded</span></p>
                )}
                {/* what the sound is doing lies over the song, which nobody presses: it comes and goes and no fader moves */}
                {notice && <div className={"nwnote" + (notice.alert ? " bad" : "")} role={notice.alert ? "alert" : "status"}><Icon n={notice.alert ? "warn" : "info"} /><span>{notice.text}</span></div>}
              </div>
              <div className="card hero">
                <Balance meP={meP} bandP={bandP} none={meIds.length === 0} />
                <div className="mebtns">
                  <button className="btn alt less act" aria-disabled={locked || undefined} onClick={() => { if (!locked) run(s.mix.moreMe(-1), "me"); }}><Icon n="minus" />Less me</button>
                  <button className="btn more act" aria-disabled={locked || undefined} onClick={() => { if (!locked) run(s.mix.moreMe(1), "me"); }}><Icon n="plus" />More me</button>
                </div>
                {!meIds.length ? <p className="hint todo">First tell us which sound is yours: tap its name below and turn on This is me.</p>
                  : coach && <p className="hint">More me raises your own sound and lowers the band a little. Only your own mix changes.</p>}
              </div>
            </div>
            <div className="mcol-b">
              {coach && <p className="coach">Drag a level sideways to change it. Tap a name for more.</p>}
              {/* the list's two tools ride on the line of its first group: no row of their own */}
              <div className="mixwrap">
              <div className="mixhead">
                <h3 className="sr">Everything in your mix</h3>
                <button className="btn alt compactbtn" aria-pressed={compact} title="One short row per sound" onClick={toggleCompact}>Compact</button>
              </div>
              <div className={"mixlist" + (compact ? " compact" : "")}>
                {groups.map((g) => <Group key={g.role.id} role={g.role} sources={g.list} mix={mix} locked={locked} onNote={run} />)}
              </div>
              </div>
              {/* after the last sound: the way back to the levels the engineer set, away from the thumb's daily path */}
              <button className="btn alt eng act" aria-disabled={locked || undefined} onClick={() => { if (!locked) run(s.engineersMix()); }}>Engineer's mix</button>
              <p className="hint engh">Puts every level back to what the engineer set for you.</p>
            </div>
          </div>
        </div>
      </div>
      <div className="dock">
        <Note text={note} />
        {/* one tap to any part of the mix, the click first: under the thumb, and it never scrolls away */}
        <div className="jump" role="group" aria-label="Jump to a group">
          {groups.map((g) => (
            <button key={g.role.id} className="jbtn" style={{ "--c": roleColor(g.role.hue) } as React.CSSProperties} onClick={() => jumpTo(g.role.id)}>{g.role.name}</button>
          ))}
        </div>
        <div className="vol">
          <div className="dl"><b>Volume</b><span>{notice ? <em>{notice.word}</em> : volumeWords(mix.master_db)}</span></div>
          <div className="dr">
            <Fader label="Volume" big value={mix.master_db} min={-60} max={0} disabled={locked} valueText={volumeWords(mix.master_db)} color="var(--vol)"
              onChange={(db) => run(s.mix.setMaster(db))} />
            <span className="vcap" role="img" aria-label="Safe limit, set by the sound engineer" title="Safe limit, set by the sound engineer"><Icon n="shield" /></span>
          </div>
          <Meter pick={(m) => Math.max(m.mix[0], m.mix[1])} color="var(--band)" />
        </div>
      </div>
      {sheet === "settings" && <SettingsSheet mix={mix} wake={wake} onClose={() => setSheet("none")} onStop={() => { setSheet("none"); stopListening(s); }} />}
      {sheet === "conn" && <ConnectionSheet wake={wake} onClose={() => setSheet("none")} onSettings={() => setSheet("settings")} />}
      {sheet === "pin" && <PinSheet onClose={() => setSheet("none")} />}
    </div>
  );
}
