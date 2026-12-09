// The desk app: shell (sidebar, top bar, always-visible Fade all ears), banners, and the smaller pages.

import { useContext, useEffect, useRef, useState } from "react";
import QRCode from "qrcode";
import type { DeskBackend } from "./backend";
import { errorInfo } from "./backend";
import type { ImportProgress, MusicianInfo, Patch, PatchInput } from "../core/protocol";
import { WINDOWS_DEFAULT } from "../core/protocol";
import { LICENSE_NAME, SOURCE_URL } from "../core/source";
import { LibraryPage } from "./Library";
import { MessageDialog } from "./Messages";
import { MixPage } from "./Mix";
import { PlaybackPage } from "./Playback";
import { RoutingPage } from "./Routing";
import { WaveBar } from "./WaveBar";
import {
  BackendCtx, Field, Icon, ImportCtx, LiveMeter, NavCtx, NoticeCtx, NumField, PALETTE, Page, ROLE_NAME, SoloCtx, Toggle, avatarCss, colorCss, fmtLen, dialogOpen, menuOpen, useCmd, useDesk,
} from "./ui";
import type { ImportJob, Notice, Solo } from "./ui";

const PAGES: { id: string; label: string; sub: string; group: string }[] = [
  { id: "start", label: "Get ready", sub: "What is set up and what is left before the band plays", group: "Service" },
  { id: "musicians", label: "Musicians", sub: "Who is connected and how they sound", group: "Service" },
  { id: "mix", label: "Mix", sub: "One musician's ear at a time, fader by fader", group: "Service" },
  { id: "playback", label: "Playback", sub: "The setlist, play and stop, sections and track levels", group: "Service" },
  { id: "inputs", label: "Inputs", sub: "The audio device and the names of the desk channels", group: "Setup" },
  { id: "routing", label: "Routing", sub: "Where each sound leaves the PC", group: "Setup" },
  { id: "library", label: "Library", sub: "Songs on this PC, their stems and sections", group: "Setup" },
  { id: "network", label: "Network check", sub: "Why a phone cannot join or crackles", group: "Checks" },
  { id: "latency", label: "Latency lab", sub: "Delay numbers for each phone", group: "Checks" },
  { id: "safety", label: "Safety", sub: "Limits that protect ears, and the stage lock", group: "Checks" },
];
const NAMED = /^(ch|input|in)\s*\d+$/i;
const JOIN_MS = 4000; // how long "<name> is listening" stays
const RELEASE_ASK_MS = 4000; // how long "Really release" waits for the second press

/** the PC's addresses (`join.candidates`, best first): the engineer picks the one the phones can reach */
function JoinPicker() {
  const { api, state } = useDesk();
  const cmd = useCmd();
  const j = state.join;
  const cands = j.candidates ?? [];
  if (cands.length < 2) return null;
  const host = j.join_host ?? new URL(j.http_url).hostname;
  return (
    <Field label="Address phones use"><select aria-label="Address phones use" value={host} onChange={(e) => void cmd(() => api.setJoinHost(e.target.value))}>
      {!cands.includes(host) && <option value={host}>{host}</option>}
      {cands.map((c) => <option key={c} value={c}>{c}</option>)}</select></Field>
  );
}

/** a real QR code of the join address; the phone's "Scan QR code" reads it */
function Qr({ text }: { text: string }) {
  const [svg, setSvg] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    void QRCode.toString(text, { type: "svg", margin: 1, errorCorrectionLevel: "M" }).then((s) => { if (live) setSvg(s); });
    return () => { live = false; };
  }, [text]);
  return <div className="qr" role="img" aria-label={"QR code of " + text} data-testid="join-qr" dangerouslySetInnerHTML={{ __html: svg ?? "" }} />;
}

export function App({ backend, initialPage }: { backend: DeskBackend; initialPage?: string }) {
  const [notice, setNotice] = useState<Notice | null>(null);
  return (
    <BackendCtx.Provider value={backend}>
      <NoticeCtx.Provider value={setNotice}>
        <Shell notice={notice} initialPage={initialPage ?? "start"} />
      </NoticeCtx.Provider>
    </BackendCtx.Provider>
  );
}

const MENU_KEY = "wedgeless.menu"; // "open" or "slim": the menu's words or its icons survive a reload
const NARROW = "(max-width: 1340px)"; // below this the menu is the strip of icons (PLAN-PLAYER section 6)
/** the window is too narrow for the menu's words beside the page */
function useNarrow(): boolean {
  const ask = () => typeof globalThis.matchMedia === "function" && globalThis.matchMedia(NARROW).matches;
  const [narrow, setNarrow] = useState(ask);
  useEffect(() => {
    if (typeof globalThis.matchMedia !== "function") return;
    const m = globalThis.matchMedia(NARROW);
    const on = () => setNarrow(m.matches);
    m.addEventListener("change", on);
    return () => m.removeEventListener("change", on);
  }, []);
  return narrow;
}

function Shell({ notice, initialPage }: { notice: Notice | null; initialPage: string }) {
  const { api, snap, state } = useDesk();
  const cmd = useCmd();
  const [page, go] = useState(PAGES.some((p) => p.id === initialPage) ? initialPage : "start");
  const [musician, pick] = useState<string | null>(null);
  const [numbers, setNumbers] = useState(false);
  const [messaging, setMessaging] = useState(false);
  // the menu: with its words or as a strip of icons, the engineer's choice on every page, kept on this PC; before any choice
  // it is icons where the page needs the width. On a narrow window it is always icons and opens over the page for one choice.
  const [menu, setMenu] = useState(() => globalThis.localStorage?.getItem(MENU_KEY) ?? null);
  const [peek, setPeek] = useState(false);
  const narrow = useNarrow();
  const show = page === "playback" || page === "mix";
  const slim = narrow ? !peek : menu === null ? show : menu === "slim";
  const toggleMenu = () => {
    if (narrow) { setPeek(!peek); return; }
    const next = slim ? "open" : "slim";
    setMenu(next);
    globalThis.localStorage?.setItem(MENU_KEY, next);
  };
  const [solos, setSolos] = useState<Solo[]>([]);
  const faded = state.ears_faded;
  const post = useContext(NoticeCtx);

  useEffect(() => post(null), [page, post]); // a refusal belongs to the page it happened on

  // a musician who starts listening gets a short notice; the first snapshot is the load, so nobody there is "new"
  const [joins, setJoins] = useState<{ id: string; name: string; at: number }[]>([]);
  const seen = useRef<Set<string> | null>(null);
  useEffect(() => {
    const now = state.musicians.filter((m) => m.joined);
    const before = seen.current;
    seen.current = new Set(now.map((m) => m.id));
    const fresh = before === null ? [] : now.filter((m) => !before.has(m.id));
    if (fresh.length > 0) setJoins((cur) => [...cur, ...fresh.map((m) => ({ id: m.id, name: m.name, at: Date.now() }))]);
  }, [state.musicians]);
  useEffect(() => { // each one leaves by itself
    if (joins.length === 0) return;
    const wait = Math.max(0, Math.min(...joins.map((j) => j.at + JOIN_MS - Date.now())));
    const t = setTimeout(() => setJoins((cur) => cur.filter((j) => Date.now() < j.at + JOIN_MS)), wait);
    return () => clearTimeout(t);
  }, [joins]);

  const [importing, setImporting] = useState<string | null>(null);
  const [progress, setProgress] = useState<ImportProgress | null>(null);
  const [imported, setImported] = useState<ImportJob["done"]>(null);
  const [importError, setImportError] = useState<string | null>(null);
  useEffect(() => api.onImportProgress((p) => setProgress(p.state === "running" ? p : null)), [api]);
  const importJob: ImportJob = {
    busy: importing !== null, path: importing, progress, done: imported,
    start: (path) => {
      setImporting(path); setProgress(null); setImported(null); setImportError(null);
      api.importSong(path).then(
        (r) => { setImported(r); setImporting(null); setProgress(null); },
        (e: unknown) => { setImportError(errorInfo(e).message); setImporting(null); setProgress(null); },
      );
    },
    take: () => setImported(null),
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.repeat && !e.defaultPrevented && !dialogOpen() && !menuOpen()) void cmd(() => api.fadeAllEars()); // Esc fades all ears, unless a dialog or a menu is open: that one closes instead
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [api, cmd]);

  const same = (a: Solo, source: string, id: string | null) => a.source === source && a.musicianId === id;
  const soloApi = {
    solos,
    isSolo: (source: string, id: string | null) => solos.some((s) => same(s, source, id)),
    toggle: (source: string, id: string | null) => {
      const on = !solos.some((s) => same(s, source, id));
      void cmd(async () => {
        await api.setSolo(source, id, on);
        setSolos((cur) => (on ? [...cur, { source, musicianId: id }] : cur.filter((s) => !same(s, source, id))));
      });
    },
    clear: () => void cmd(async () => {
      await Promise.all(solos.map((s) => api.setSolo(s.source, s.musicianId, false)));
      setSolos([]);
    }),
  };
  const nameOf = (source: string) => source.startsWith("in:") ? state.patch.inputs.find((i) => "in:" + i.in === source)?.name ?? source
    : source === "fx:reverb" ? "Reverb" : source === "fx:delay" ? "Delay" : source === "click" ? "Click" : source === "guide" ? "Guide"
    : source.startsWith("grp:") ? snap.catalog.library.groups.find((g) => "grp:" + g.id === source)?.name ?? source : source;
  const mname = (id: string | null) => state.musicians.find((m) => m.id === id)?.name ?? "everyone";
  const listening = solos.map((s) => s.source === "house" ? "the house mix" : s.source.startsWith("mix:") ? mname(s.source.slice(4)) + "'s whole mix" : nameOf(s.source) + " in " + mname(s.musicianId) + "'s mix").join(", ");
  const joined = state.musicians.filter((m) => m.joined).length;
  // the newest alert stays until it is read; a newer one shows again
  const newest = snap.alerts[snap.alerts.length - 1];
  const [read, setRead] = useState<typeof newest | undefined>(undefined);
  const lastAlert = newest === read ? undefined : newest;
  const cur = PAGES.find((p) => p.id === page)!;
  const groups = [...new Set(PAGES.map((p) => p.group))];
  const dev = snap.catalog.devices.find((d) => d.driver === state.patch.device.driver && d.name === state.patch.device.input_name);
  const devOk = snap.connected && state.device.ok;
  // the chips keep their words while there is room, and keep their name for a screen reader at every width
  // the Windows default has no inputs: the chip says what it really does (CORE-API 11, 2026-11-30)
  // with the engine lost nobody knows the device's state: the chip says so instead of repeating the last news
  const devWord = !snap.connected ? "Desk input unknown" : (state.device.ok ? (dev && dev.inputs === 0 ? "Sound ready, no inputs" : "Desk input ready") : "Desk input missing") + (numbers && dev ? " (" + dev.inputs + " in, " + dev.outputs + " out)" : "");
  const heardWord = joined + " of " + state.musicians.length + " listening";

  return (
    <NavCtx.Provider value={{ page, go, musician, pick, numbers }}>
      <SoloCtx.Provider value={soloApi}>
        <ImportCtx.Provider value={importJob}>
        <div className={"app" + (show ? " show" : "") + (slim ? " slim" : "") + (narrow && peek ? " peek" : "")}>
          <a className="skip" href="#main">Skip to the page</a>
          <nav className="side" aria-label="Pages">
            <div className="brand"><span className="logo" aria-hidden="true"><Icon n="wire" /></span><b>Wedgeless</b>
              <button className="railtg icob" aria-expanded={!slim} aria-label={slim ? "Expand the menu" : "Shrink the menu"} title={slim ? "Expand the menu" : "Shrink the menu to icons"} onClick={toggleMenu}><Icon n="menu" /></button>
            </div>
            {groups.map((g) => (
              <div className="navg" key={g}>
                <span className="navh">{g}</span>
                {PAGES.filter((p) => p.group === g).map((p) => (
                  <button key={p.id} className="nav" aria-label={p.label} data-tip={p.label} aria-current={page === p.id ? "page" : undefined} onClick={() => { go(p.id); setPeek(false); }}><Icon n={p.id} /><span className="navt">{p.label}</span></button>
                ))}
              </div>
            ))}
            <div className="sp" />
            <a className="srclink" href={SOURCE_URL} target="_blank" rel="noopener noreferrer" title={"Wedgeless is free software (" + LICENSE_NAME + "). Get its source code."}><span className="navt">Source code, {LICENSE_NAME}</span><span className="slimt">AGPL</span></a>
          </nav>
          <header className="top">
            <div className="ttl"><h1>{cur.label}</h1></div>
            <span className="sp" />
            <button className="chip" onClick={() => go("inputs")} title="Open Inputs" aria-label={devWord}>
              <span className={"dot " + (devOk ? "ok" : snap.connected ? "bad" : "")} /><span className="chipt">{devWord}</span>
            </button>
            <button className="chip" onClick={() => go("musicians")} title="Open Musicians" aria-label={heardWord}><span className={"dot " + (joined > 0 ? "ok" : "")} /><span className="chipt">{heardWord}</span></button>
            {state.stage_locked && <button className="chip lockchip" onClick={() => go("safety")} title="Open Safety" aria-label="Stage locked"><Icon n="lock" /><span className="chipt">Stage locked</span></button>}
            <button className="chip msgchip" onClick={() => setMessaging(true)} aria-label="Message the band" title="Message the band"><Icon n="phone" /><span className="chipt">Message the band</span></button>
            <Toggle on={numbers} label="Show numbers" onChange={setNumbers} />
            <button className={"panic" + (faded ? " faded" : "")} data-testid="panic" onClick={() => void cmd(() => (faded ? api.unfadeAllEars() : api.fadeAllEars()))}>
              <Icon n={faded ? "ear" : "quiet"} />
              <span><b>{faded ? "Bring ears back" : "Fade all ears"}</b><small>{faded ? "Sound returns quietly and rises" : "Everyone fades to quiet. Esc too."}</small></span>
            </button>
          </header>
          <WaveBar />
          <main id="main" tabIndex={-1} className={"main" + (page === "playback" ? " fill" : "")}>
            {page === "start" && <StartPage />}
            {page === "musicians" && <MusiciansPage />}
            {page === "mix" && <MixPage />}
            {page === "inputs" && <InputsPage />}
            {page === "routing" && <RoutingPage />}
            {page === "playback" && <PlaybackPage />}
            {page === "library" && <LibraryPage />}
            {page === "network" && <NetworkPage />}
            {page === "latency" && <LatencyPage />}
            {page === "safety" && <SafetyPage />}
          </main>
            {/* the notice bar: one line at the foot of the window that is always there, so a notice covers nothing and moves nothing */}
          <div className="banners" role="group" aria-label="Notices">
            <span className={"nstat" + (snap.connected ? "" : " bad")}><span className={"dot " + (snap.connected ? "ok" : "bad")} />{snap.connected ? "Engine connected" : "Engine not answering"}</span>
              {!snap.connected && <p className="banner bad" role="alert"><Icon n="warn" /><span>Lost the engine. The music may still play; this screen shows its last news. Reconnecting.</span></p>}
              {faded && <p className="banner bad" role="status"><Icon n="quiet" /><span>Ears are faded: every phone and monitor is silent.</span>
                <button onClick={() => void cmd(() => api.unfadeAllEars())}>Bring them back</button></p>}
              {!state.device.ok && <p className="banner bad" role="alert"><Icon n="warn" /><span>{state.device.message ? "Audio device: " + state.device.message : "Audio device problem" + (state.device.reason ? ": " + state.device.reason : "") + "."}</span>
                <button onClick={() => go("inputs")}>Open Inputs</button></p>}
              {lastAlert && <p className={"banner " + (lastAlert.level === "danger" ? "bad" : lastAlert.level === "warn" ? "warn" : "info")} role="status"><Icon n="info" /><span>{lastAlert.text}</span><button aria-label="Dismiss the alert" onClick={() => setRead(newest)}><Icon n="close" /></button></p>}
              {notice && <p className="banner bad" role="alert" data-code={notice.code}><Icon n="warn" /><span>{notice.message}</span><button aria-label="Dismiss" onClick={() => post(null)}><Icon n="close" /></button></p>}
              {importing !== null && page !== "library" && <p className="banner info" role="status"><span className="spin" aria-hidden="true" /><span>Importing a song{progress?.stem ? ": stem " + progress.index + " of " + progress.total + ", " + progress.percent + "%" : ""}. You can keep working.</span><button onClick={() => go("library")}>Show</button></p>}
              {imported && page !== "library" && <p className="banner info" role="status"><Icon n="check" /><span>The song is imported and waits for your review.</span><button onClick={() => go("library")}>Review it</button></p>}
              {importError && <p className="banner bad" role="alert" data-code="import"><Icon n="warn" /><span>The import did not work: {importError}</span><button aria-label="Dismiss import error" onClick={() => setImportError(null)}><Icon n="close" /></button></p>}
              {solos.length > 0 && <p className="banner solo" role="status" data-testid="listening"><Icon n="ear" /><span>Listening: {listening}</span> <button onClick={soloApi.clear}>Clear solo</button></p>}
              {joins.map((j) => <p key={j.id} className="banner info" role="status"><Icon n="ear" /><span>{j.name} is listening</span></p>)}
          </div>
          {messaging && <MessageDialog onClose={() => setMessaging(false)} />}
        </div>
        </ImportCtx.Provider>
      </SoloCtx.Provider>
    </NavCtx.Provider>
  );
}

// ---- Get ready ----

function StartPage() {
  const { snap, state } = useDesk();
  const nav = useContext(NavCtx);
  const patch = state.patch;
  const dev = snap.catalog.devices.find((d) => d.driver === patch.device.driver && d.name === patch.device.input_name);
  const named = patch.inputs.filter((i) => !NAMED.test(i.name.trim())).length;
  const devOut = snap.catalog.devices.find((d) => d.driver === patch.device.driver && d.name === patch.device.output_name)?.outputs ?? null;
  const house = patch.outputs.filter((o) => o.kind === "house");
  const offDevice = devOut === null ? 0 : patch.outputs.filter((o) => (o.stereo ? o.out + 1 : o.out) > devOut).length;
  const listen = patch.outputs.some((o) => o.kind === "listen");
  const songs = snap.catalog.songs;
  const marked = songs.filter((s) => s.sections.length > 0).length;
  const setName = snap.catalog.setlists.find((l) => l.id === state.setlist.id)?.name;
  const joined = state.musicians.filter((m) => m.joined).length;
  const leaders = state.musicians.filter((m) => m.role === "leader").length;
  const steps: { id: string; title: string; done: boolean; text: string; go: string; action: string }[] = [
    { id: "device", title: "Audio device", done: state.device.ok, go: "inputs", action: "Open Inputs",
      text: state.device.ok ? patch.device.input_name + (dev ? ": " + dev.inputs + " inputs, " + dev.outputs + " outputs" : "") + (dev && dev.inputs === 0 ? ". No inputs: musicians hear the tracks only" : "") + "."
        : state.device.message ?? "No working audio device. Pick the desk's USB card." },
    { id: "names", title: "Channel names", done: named > 0, go: "inputs", action: "Name channels",
      text: named > 0 ? named + " of " + patch.inputs.length + " channels have a name. Musicians see these names on their phones." : "No channel has a name yet. Name them so musicians know what each fader is." },
    { id: "routing", title: "Outputs", done: house.length > 0 && offDevice === 0, go: "routing", action: "Open Routing",
      text: offDevice > 0 ? offDevice + " output rows point at outputs this device does not have." : house.length === 0 ? "Nothing goes to the house yet."
        : "Tracks go to the house on " + house.length + (house.length === 1 ? " output" : " outputs") + (listen ? "; your headphones have a Listen output." : "; no Listen output for your headphones.") },
    { id: "musicians", title: "Musicians", done: state.musicians.length > 0, go: "musicians", action: state.musicians.length ? "Open Musicians" : "Add musicians",
      text: state.musicians.length === 0 ? "Add everyone who will listen on a phone, and mark the worship leader."
        : state.musicians.length + (state.musicians.length === 1 ? " musician" : " musicians") + ", " + (leaders ? leaders + " can lead from the phone (needs the leader PIN)" : "nobody is marked as leader") + "." },
    { id: "songs", title: "Songs", done: songs.length > 0, go: "library", action: songs.length ? "Open Library" : "Import a song",
      text: songs.length === 0 ? "Import the multitracks for this service." : songs.length + (songs.length === 1 ? " song" : " songs") + ", " + marked + " with sections marked for jumps and loops." },
    { id: "setlist", title: "Setlist", done: !!state.setlist.id && state.setlist.items.length > 0, go: "playback", action: state.setlist.id ? "Open Playback" : "Build the setlist",
      text: state.setlist.id ? (setName ?? "A setlist") + " is loaded with " + state.setlist.items.length + (state.setlist.items.length === 1 ? " song." : " songs.") : "No setlist is loaded, so Play has nothing to start." },
    { id: "soundcheck", title: "Sound check", done: joined > 0, go: "mix", action: "Open Mix",
      text: state.musicians.length === 0 ? "Comes after the musicians are added." : joined + " of " + state.musicians.length + " phones are listening. Set each musician's mix, then save it as their default." },
  ];
  const left = steps.filter((s) => !s.done).length;
  const first = steps.find((s) => !s.done)?.id; // the one thing to do next carries the accent; the rest wait
  return (
    <Page title={left === 0 ? "Ready to play" : left + (left === 1 ? " thing" : " things") + " left to set up"} sub="Top to bottom is the order that works. Nothing here blocks you.">
      <div className="startgrid">
      <div className="startcol">
      <ol className="steps" aria-label="Setup steps">
        {steps.map((s, i) => (
          <li key={s.id} className={"step" + (s.done ? " done" : s.id === first ? " first" : "")} data-step={s.id} data-done={s.done}>
            <span className="stepn" aria-hidden="true">{s.done ? <Icon n="check" /> : i + 1}</span>
            <div><h3>{s.title}</h3><p>{s.text}</p></div>
            <button className={s.id === first ? "primary" : ""} aria-label={s.action + " (" + s.title + ")"} onClick={() => nav.go(s.go)}>{s.action}</button>
          </li>
        ))}
      </ol>
      <section className="card rcard" aria-label="Setlist today">
        <h3>Setlist today{setName && <small title={setName}>{setName}</small>}</h3>
        {state.setlist.items.length === 0 ? <p className="note">No setlist is loaded. Build one on Playback, under Plan.</p> : (
          <ol className="rlist songsnow">
            {state.setlist.items.map((it, i) => {
              const s = songs.find((x) => x.id === it.song_id);
              const at = state.transport.index ?? state.setlist.index;
              return (
                <li key={it.id ?? i} className={at === i ? "now" : ""}>
                  <i>{i + 1}</i><b title={s?.title ?? it.song_id}>{s?.title ?? it.song_id}</b>
                  <span>{s?.key ?? "-"}</span><span className="rnum">{s ? s.bpm : "-"}</span><span className="rnum">{s ? fmtLen(s.length_samples) : "-"}</span>
                </li>
              );
            })}
          </ol>
        )}
      </section>
      </div>
      <div className="startcol glancecol">
      <aside className="card glance" aria-label="At a glance">
        <h3>{left === 0 ? "Everything is set" : "Next: " + (steps.find((s) => s.id === first)?.title ?? "")}</h3>
        <dl className="stats">
          <dt>Sound</dt><dd className={state.device.ok ? "" : "err"}>{state.device.ok ? "Running" : "No device"}</dd>
          <dt>Phones</dt><dd>{joined} of {state.musicians.length} listening</dd>
          <dt>Setlist</dt><dd>{setName ? setName + ", " + state.setlist.items.length + (state.setlist.items.length === 1 ? " song" : " songs") : "None loaded"}</dd>
          <dt>Songs</dt><dd>{songs.length}, {marked} with sections</dd>
        </dl>
        {left === 0
          ? <button className="primary big" onClick={() => nav.go("playback")}>Start the service</button>
          : <p className="note">The step marked in apricot is the one to do now. The rest can wait.</p>}
      </aside>
      <section className="card rcard" aria-label="Musicians now">
        <h3>Musicians<small>{joined} of {state.musicians.length} listening</small></h3>
        {state.musicians.length === 0 ? <p className="note">Nobody yet. Add the band on Musicians.</p> : (
          <ul className="rlist">
            {state.musicians.map((m) => {
              const ph = m.joined ? snap.phones.find((p) => p.musician_id === m.id) : undefined;
              const drops = ph ? ph.underruns + ph.lost : 0;
              return (
                <li key={m.id} className={drops > 0 ? "warn" : ""}>
                  <span className={"dot " + (m.joined ? "ok" : "")} /><b title={m.name}>{m.name}</b>
                  <span>{m.joined ? (drops > 0 ? "Crackles" : "Listening") : "Not joined"}</span>
                  <span className="rnum">{ph && ph.latency_ms !== null ? ph.latency_ms.toFixed(0) + " ms" : ""}</span>
                </li>
              );
            })}
          </ul>
        )}
      </section>
      <section className="card rcard" aria-label="Last alerts">
        <h3>Last alerts</h3>
        {snap.alerts.length === 0 ? <p className="note">Nothing to report. What the engine and the phones say appears here.</p> : (
          <ul className="rlist">
            {snap.alerts.slice(-5).reverse().map((a, i) => (
              <li key={i} className={a.level === "info" ? "" : "warn"}><span className={"dot " + (a.level === "danger" ? "bad" : a.level === "warn" ? "warn" : "")} /><b title={a.text}>{a.text}</b><span /><span /></li>
            ))}
          </ul>
        )}
      </section>
      </div>
      </div>
    </Page>
  );
}

// ---- Musicians ----

/** the delay a musician hears: the phone's own ear delay from its stats (CORE-API 11, 2026-11-27 wave 3), null while
 * the phone has no figure; the round trip is a different thing */
const delayWord = (ms: number) => (ms < 30 ? "Very low" : ms < 60 ? "Low" : ms < 120 ? "Fair" : "Slow");
const soundWord = (drops: number) => (drops === 0 ? "Steady" : drops < 30 ? "A few crackles" : "Crackles");

function MusicianCard({ m }: { m: MusicianInfo }) {
  const { api, snap } = useDesk();
  const cmd = useCmd();
  const nav = useContext(NavCtx);
  const [name, setName] = useState<string | null>(null);
  const [sure, setSure] = useState(false);
  const [releaseSure, setReleaseSure] = useState(false); // Release frees a seat mid-service: it asks first
  // both questions close by themselves, and the second half of a double-click is never their answer (e.detail below)
  useEffect(() => {
    if (!releaseSure && !sure) return;
    const t = setTimeout(() => { setReleaseSure(false); setSure(false); }, RELEASE_ASK_MS);
    return () => clearTimeout(t);
  }, [releaseSure, sure]);
  const [nums, setNums] = useState(false);
  const st = m.joined ? snap.phones.find((p) => p.musician_id === m.id) : undefined;
  const drops = st ? st.underruns + st.lost : 0;
  return (
    <article className={"card pc" + (m.joined ? "" : " off")} aria-label={m.name}>
      <div className="ph">
        <span className="av" style={{ background: avatarCss(m.id) }} aria-hidden="true">{m.name.slice(0, 1).toUpperCase()}</span>
        {name === null ? (
          <div className="pn"><h3 title={m.name}>{m.name}</h3>
            <p className="pstat"><span>{m.role === "leader" ? "Leader" : "Musician"}</span><span className={"pill " + (m.joined ? "ok" : "off")}><span className={"dot " + (m.joined ? "ok" : "")} />{m.joined ? "Listening" : "Not joined yet"}</span></p></div>
        ) : (
          <form className="pn" onSubmit={(e) => { e.preventDefault(); void cmd(() => api.renameMusician(m.id, name.trim())).then(() => setName(null)); }}>
            <input aria-label={"New name for " + m.name} autoFocus value={name} onChange={(e) => setName(e.target.value)} />
            <button type="submit" className="primary" disabled={!name.trim()}>Save</button>
          </form>
        )}
      </div>
      {m.joined ? (
        <>
          <div className="earrow"><span>Ear</span><LiveMeter flat pick={(ms) => { const l = ms.mixes[m.id]; return l ? Math.max(l[0] ?? -120, l[1] ?? -120) : null; }} /></div>
          <div className="facts">
            <div className="fact"><span>Delay</span><b>{st?.latency_ms != null ? delayWord(st.latency_ms) : "Measuring"}</b></div>
            <div className="fact"><span>Path</span><b>{!st ? "-" : st.transport === "webrtc" ? "WebRTC" : "WebSocket"}</b></div>
            <div className="fact"><span>Sound</span><b>{st ? soundWord(drops) : "Measuring"}</b></div>
            <div className="fact"><span>Buffer</span><b>{st ? st.buffer_ms.toFixed(0) + " ms" : "-"}</b></div>
          </div>
        </>
      ) : <p className="note">Waiting for {m.name}. They scan the code or type the address on their phone, pick this name and type the band password.</p>}
      {(nums || nav.numbers) && (
        <dl className="stats">
          <dt>Round trip</dt><dd>{st ? st.rtt_ms.toFixed(0) + " ms" : "-"}</dd>
          <dt>Buffer</dt><dd>{st ? st.buffer_ms.toFixed(0) + " ms" : "-"}</dd>
          <dt>Dropouts</dt><dd>{st ? st.underruns + " underruns, " + st.lost + " lost" : "-"}</dd>
          <dt>Phone output</dt><dd>{st?.output_latency_ms != null ? st.output_latency_ms.toFixed(0) + " ms (browser estimate)" : "-"}</dd>
        </dl>
      )}
      <div className="pa">
        <button className="edit" onClick={() => { nav.pick(m.id); nav.go("mix"); }}>Edit mix</button>
        <button aria-pressed={nums} onClick={() => setNums(!nums)}>Numbers</button>
        <button onClick={() => setName(m.name)}>Rename</button>
      </div>
      <div className="pa2">
        <label>Role <select value={m.role} onChange={(e) => void cmd(() => api.setMusicianRole(m.id, e.target.value as "musician" | "leader"))}>
          <option value="musician">Musician</option><option value="leader">Leader</option></select></label>
        {releaseSure
          ? <button className="sm danger" onClick={(e) => { if (e.detail > 1) return; setReleaseSure(false); void cmd(() => api.releaseMusician(m.id)); }}>Really release</button>
          : <button className="sm" disabled={!m.joined} title="Disconnects this phone so the name is free again" onClick={() => setReleaseSure(true)}>Release</button>}
        {sure ? <button className="sm danger" onClick={(e) => { if (e.detail > 1) return; void cmd(() => api.removeMusician(m.id)); }}>Really remove</button> : <button className="sm" onClick={() => setSure(true)}>Remove</button>}
      </div>
    </article>
  );
}

function MusiciansPage() {
  const { api, snap, state } = useDesk();
  const cmd = useCmd();
  const [newPassword, setNewPassword] = useState("");
  const [name, setName] = useState("");
  const [role, setRole] = useState<"musician" | "leader">("musician");
  const [pins, setPins] = useState({ leader: "", engineer: "" });
  const [pinMsg, setPinMsg] = useState<string | null>(null);
  const okPin = (p: string) => p === "" || /^[0-9]{6}$/.test(p);
  const savePins = async () => {
    const ok = await cmd(async () => {
      await api.setPins({ ...(pins.leader ? { leaderPin: pins.leader } : {}), ...(pins.engineer ? { engineerPin: pins.engineer } : {}) });
      return true;
    });
    setPinMsg(ok ? "PINs saved. Old sign-ins stop working." : null);
    if (ok) setPins({ leader: "", engineer: "" });
  };
  return (
    <Page title="Who is playing" sub="One card for each phone. Everyone, lead vocals included, listens through Wedgeless." wide>
      <div className="mgrid">
        <div className="mcol">
          <form className="card addm" aria-label="Add musician" onSubmit={(e) => { e.preventDefault(); void cmd(() => api.addMusician(name.trim(), role)).then(() => { setName(""); setRole("musician"); }); }}>
            <Field label="Name" className="grow"><input autoComplete="off" value={name} placeholder="Ana" onChange={(e) => setName(e.target.value)} /></Field>
            <Field label="Role"><select value={role} onChange={(e) => setRole(e.target.value as "musician" | "leader")}><option value="musician">Musician</option><option value="leader">Leader</option></select></Field>
            <button type="submit" className="primary" disabled={!name.trim()}><Icon n="plus" />Add musician</button>
          </form>
          {state.musicians.length === 0 && (
            <div className="emptyst"><Icon n="musicians" /><h3>No musicians yet</h3><p>Add each person who will listen on a phone. They then pick their name on the phone.</p></div>
          )}
          <div className="cards">{state.musicians.map((m) => <MusicianCard key={m.id} m={m} />)}</div>
          <div className="mrow2">
            <section className="card" aria-label="PINs">
              <h3>PINs</h3>
              <p className="note">Six digits. The leader PIN lets a leader run playback from the phone. The engineer PIN opens this desk on another computer. Saving a PIN signs that role out.</p>
              <div className="fgrid two">
                <Field label="Leader PIN"><input inputMode="numeric" autoComplete="off" maxLength={6} aria-invalid={!okPin(pins.leader) || undefined} value={pins.leader} onChange={(e) => setPins({ ...pins, leader: e.target.value })} /></Field>
                <Field label="Engineer PIN"><input inputMode="numeric" autoComplete="off" maxLength={6} aria-invalid={!okPin(pins.engineer) || undefined} value={pins.engineer} onChange={(e) => setPins({ ...pins, engineer: e.target.value })} /></Field>
              </div>
              <div className="row"><button disabled={(!pins.leader && !pins.engineer) || !okPin(pins.leader) || !okPin(pins.engineer)} onClick={() => void savePins()}>Save PINs</button>
                {pinMsg && <p className="note okmsg" role="status">{pinMsg}</p>}</div>
            </section>
            <section className="card" aria-label="What every phone does">
              <h3>What every phone does</h3>
              <ul className="lst">
                <li><Icon n="tap" />Sound starts only after a tap on Start listening.</li>
                <li><Icon n="phone" />The screen stays on. Locking it can stop the sound.</li>
                <li><Icon n="wire" />Wired headphones only. Bluetooth is late.</li>
                <li><Icon n="ear" />Sound starts quiet and rises on its own.</li>
              </ul>
            </section>
          </div>
        </div>
        <aside className="join">
          <section className="card" aria-label="Join address">
            <h3>Join the band</h3>
            <Qr text={state.join.http_url} />
            <p className="note ctr">Phone camera, or type this in the browser:</p>
            <p className="addr" data-testid="join-url">{state.join.http_url}</p>
            <p className="pwrow"><span>Band password</span><b data-testid="band-password">{state.join.band_password}</b></p>
            {snap.wifiName && <p className="pwrow"><span>WiFi to join first</span><b className="wifi">{snap.wifiName}</b></p>}
            <JoinPicker />
            <form className="frm" aria-label="Change band password" onSubmit={(e) => { e.preventDefault(); void cmd(() => api.setBandPassword(newPassword.trim())).then(() => setNewPassword("")); }}>
              <Field label="New band password"><input aria-label="New band password" placeholder="A word and a number" value={newPassword} autoComplete="off" onChange={(e) => setNewPassword(e.target.value)} /></Field>
              <button type="submit" disabled={!newPassword.trim()}>Change password</button>
            </form>
          </section>
        </aside>
      </div>
    </Page>
  );
}

// ---- Inputs ----

function InputsPage() {
  const { api, state, snap } = useDesk();
  const cmd = useCmd();
  // Edits build on the last patch SENT, not on the last one the engine echoed: a name typed and a role picked right
  // after it would otherwise send the old name back with the new role.
  const sentPatch = useRef<{ patch: Patch; n: number } | null>(null);
  const [, redraw] = useState(0);
  const patch = sentPatch.current?.patch ?? state.patch;
  const { confirmed: _c, ...base } = patch; // the server writes confirmed; never send it back
  const send = (inputs: PatchInput[]) => {
    const next = { ...base, inputs };
    const n = (sentPatch.current?.n ?? 0) + 1;
    sentPatch.current = { patch: next, n };
    redraw(n);
    void cmd(() => api.setRouting(next)).finally(() => {
      if (sentPatch.current?.n === n) { sentPatch.current = null; redraw(-n); } // the engine's state is the truth again
    });
  };
  const setInput = (i: number, p: Partial<PatchInput>) => send(patch.inputs.map((x, j) => (j === i ? { ...x, ...p } : x)));
  // a stereo input uses its channel and the next one (ROUTING section 2: no number twice): ticking Stereo takes the next input into the pair, unticking gives it back
  const setStereo = (i: number, stereo: boolean) => {
    const n = patch.inputs[i]!.in;
    const rest = patch.inputs.filter((x) => x.in !== n + 1).map((x) => (x.in === n ? { ...x, stereo } : x));
    const inputs = stereo || patch.inputs.some((x) => x.in === n + 1) ? rest
      : [...rest, { in: n + 1, name: "Ch " + (n + 1), role: "other", color: null, stereo: false }].sort((a, b) => a.in - b.in);
    send(inputs);
  };
  const devices = snap.catalog.devices;
  const cur = devices.findIndex((d) => d.driver === patch.device.driver && d.name === patch.device.input_name);
  const dev = cur >= 0 ? devices[cur]! : null;
  const devIn = dev !== null ? dev.inputs : null;
  // FlexASIO's exclusive mode lives in its own settings file and the engine writes it on device.select (CORE-API 11,
  // 2026-11-27 wave 2; ROUTING 1). null: nothing is chosen here, the driver's own file decides.
  const setExclusive = (exclusive: boolean) => void cmd(() => api.selectDevice({ ...patch.device, exclusive }));
  const used = new Set(patch.inputs.flatMap((x) => (x.stereo ? [x.in, x.in + 1] : [x.in])));
  let free = 1;
  while (used.has(free)) free++;
  const canAdd = devIn === null || free <= devIn;
  const unnamed = patch.inputs.filter((x) => NAMED.test(x.name.trim()));
  return (
    <Page title="Desk channels" sub="Name what is on each channel. Musicians see these names, and a channel with no use only clutters their phone.">
      <section className="card" aria-label="Audio device">
        <h3>Audio device</h3>
        <div className="row end">
          <Field label="Device" className="grow"><select aria-label="Device" value={cur} onChange={(e) => void cmd(() => { const d = devices[Number(e.target.value)]!; return api.selectDevice({ driver: d.driver, input_name: d.name, output_name: d.name, block: patch.device.block, exclusive: d.exclusive === "settable" ? patch.device.exclusive ?? null : null }); })}>
            {cur < 0 && <option value={-1}>{patch.device.input_name || "No device"} (not in the list)</option>}
            {devices.map((d, i) => { const practice = d.driver === "wasapi" && d.name === WINDOWS_DEFAULT; return <option key={i} value={i}>{practice ? WINDOWS_DEFAULT + " (this PC, for practice)" : d.driver.toUpperCase() + ": " + d.name + " (" + d.inputs + " in, " + d.outputs + " out)"}</option>; })}</select></Field>
          <Field label="Block"><select aria-label="Block" value={patch.device.block} onChange={(e) => void cmd(() => api.selectDevice({ ...patch.device, block: Number(e.target.value) as 64 | 128 | 256 }))}>
            {[64, 128, 256].map((b) => <option key={b} value={b}>{b} frames ({((b / 48000) * 1000).toFixed(1)} ms)</option>)}</select></Field>
        </div>
        {dev !== null && dev.driver === "wasapi" && dev.name === WINDOWS_DEFAULT && (
          <p className="note">For practice at this PC: plays on {state.device.opened ?? "the Windows default output"}. Windows converts the rate, which adds delay. It stays on that output until you choose again. For a service choose the mixer's device.</p>
        )}
        {dev?.exclusive === "settable" && (
          <fieldset className="excl">
            <legend>Sound card use</legend>
            <label className="chk"><input type="radio" name="exclusive" checked={patch.device.exclusive === true} onChange={() => setExclusive(true)} /> Exclusive: lowest delay, other apps on this PC go silent</label>
            <label className="chk"><input type="radio" name="exclusive" checked={patch.device.exclusive === false} onChange={() => setExclusive(false)} /> Shared: other apps keep playing, a little more delay</label>
            {patch.device.exclusive == null && <p className="note">FlexASIO's own file decides.</p>}
          </fieldset>
        )}
        {dev?.exclusive === "shared_only" && <p className="note">Shared (this driver cannot run exclusive).</p>}
        <p className="note"><span className={"dot " + (state.device.ok ? "ok" : "bad")} /> {state.device.ok ? (dev !== null && dev.inputs === 0 ? "The device is running." : "The device is running at 48 kHz.") : (state.device.message ?? ("The device is not running" + (state.device.reason ? " (" + state.device.reason + ")." : "."))).replace(/\.*$/, ".")}{dev !== null && dev.inputs === 0 ? "" : " One device carries the inputs and the outputs."}</p>
      </section>
      <div className="row between">
        <p className="note">{patch.inputs.length} channels in use{devIn !== null ? " of " + devIn + " on the device" : ""}.</p>
        <div className="row">
          {unnamed.length > 0 && unnamed.length < patch.inputs.length && <button onClick={() => send(patch.inputs.filter((x) => !NAMED.test(x.name.trim())))}>Remove the {unnamed.length} unnamed channels</button>}
          <button disabled={!canAdd} onClick={() => send([...patch.inputs, { in: free, name: "Ch " + free, role: "other", color: null, stereo: false }].sort((a, b) => a.in - b.in))}>Add channel {canAdd ? free : ""}</button>
        </div>
      </div>
      <table className="tbl" aria-label="Channels">
        <thead><tr><th>In</th><th>Name</th><th>What it is</th><th>Colour</th><th>Stereo pair</th><th /></tr></thead>
        <tbody>
          {patch.inputs.map((inp, i) => (
            <tr key={inp.in}>
              <td className="numc"><span className="sw" style={{ background: colorCss(inp.color, inp.role) }} /> {inp.in}{inp.stereo ? "-" + (inp.in + 1) : ""}</td>
              <td><input aria-label={"Name of input " + inp.in} defaultValue={inp.name} key={inp.name} onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
                onBlur={(e) => e.target.value !== inp.name && e.target.value.trim() && setInput(i, { name: e.target.value.trim() })} /></td>
              <td><select aria-label={"Role of input " + inp.in} value={inp.role} onChange={(e) => setInput(i, { role: e.target.value })}>
                {[...new Set([inp.role, "drums", "percussion", "bass", "keys", "guitar", "vocals", "other"])].map((r) => <option key={r} value={r}>{ROLE_NAME[r] ?? r}</option>)}</select></td>
              <td><select aria-label={"Colour of input " + inp.in} value={inp.color ?? ""} onChange={(e) => setInput(i, { color: e.target.value || null })}>
                <option value="">By what it is</option>
                {PALETTE.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}</select></td>
              <td><label className="chk"><input type="checkbox" aria-label={"Stereo input " + inp.in} checked={inp.stereo} onChange={(e) => setStereo(i, e.target.checked)} /> {inp.stereo ? "with " + (inp.in + 1) : ""}</label></td>
              <td><button className="icob" aria-label={"Remove input " + inp.in} title="Remove this channel from every mix" onClick={() => send(patch.inputs.filter((_, j) => j !== i))}><Icon n="trash" /></button></td>
            </tr>
          ))}
          {patch.inputs.length === 0 && <tr><td colSpan={6} className="empty">No channels. Add the desk channels the band plays through.</td></tr>}
        </tbody>
      </table>
    </Page>
  );
}

// ---- Network check ----

type Level = "ok" | "look" | "know";
function NetworkPage() {
  const { snap, state } = useDesk();
  const nav = useContext(NavCtx);
  const [runs, setRuns] = useState(1);
  const phones = snap.phones.filter((p) => state.musicians.some((m) => m.id === p.musician_id && m.joined));
  const worstRtt = Math.max(0, ...phones.map((p) => p.rtt_ms));
  const drops = phones.reduce((n, p) => n + p.underruns + p.lost, 0);
  const checks: { name: string; level: Level; text: string; todo: string }[] = [
    { name: "Engine", level: snap.connected ? "ok" : "look", text: snap.connected ? "Connected" : "Not connected", todo: "Start the wedgeless program on this PC and reload." },
    { name: "Audio device", level: state.device.ok ? "ok" : "look", text: state.device.ok ? "Open" : "Problem: " + (state.device.reason ?? "unknown"), todo: "Check the USB cable and the driver, then pick the device on Inputs." },
    { name: "Join address", level: snap.joinUrl.startsWith("http://") ? "ok" : "look", text: snap.joinUrl, todo: "Phones open this plain address on the stage WiFi. Pick the address of the stage WiFi below, and give the PC a fixed address on the router." },
    { name: "WiFi", level: snap.wifiName ? "ok" : "know", text: snap.wifiName ?? "Name not known", todo: "Use a router dedicated to the stage, 5 GHz, with the PC on a cable." },
    { name: "Phones joined", level: phones.length > 0 ? "ok" : "know", text: phones.length + " sending stats", todo: "Open the address on each phone and pick a name." },
    { name: "Delay", level: phones.length === 0 ? "know" : worstRtt < 30 ? "ok" : "look", text: phones.length ? "Slowest round trip " + worstRtt.toFixed(0) + " ms" : "No phone to measure yet", todo: phones.length === 0 ? "Join one phone, then look here again." : "Move the phone closer to the router or switch the buffer to Safer on that phone." },
    { name: "Dropouts", level: phones.length === 0 ? "know" : drops === 0 ? "ok" : "look", text: phones.length === 0 ? "No phone to measure yet" : drops + " underruns or lost packets", todo: phones.length === 0 ? "Join one phone, then look here again." : "Use Safer buffer on the phones that drop out; close other apps on them." },
    { name: "Ears", level: state.ears_faded ? "look" : "ok", text: state.ears_faded ? "Faded" : "Live", todo: "Press Bring ears back when the stage is ready." },
  ];
  return (
    <Page title="Is the network ready?" sub="Nothing here blocks you.">
      <ul className="checks" key={runs}>
        {checks.map((c) => (
          <li key={c.name} className={"check " + c.level}>
            <span className={"cicon " + c.level} aria-hidden="true"><Icon n={c.level === "ok" ? "check" : c.level === "look" ? "warn" : "info"} /></span>
            <div><h3>{c.name}</h3><p>{c.text}</p>
              {c.level !== "ok" && <details><summary>What to do</summary><p>{c.todo}</p></details>}</div>
            <span className={"pill " + (c.level === "ok" ? "ok" : c.level === "look" ? "warn" : "off")}>{c.level === "ok" ? "Ready" : c.level === "look" ? "Look at this" : "Good to know"}</span>
          </li>
        ))}
      </ul>
      <JoinPicker />
      <div className="row"><button onClick={() => setRuns(runs + 1)}>Check again</button><button className="primary" onClick={() => nav.go("mix")}>Continue anyway</button></div>
    </Page>
  );
}

// ---- Latency lab ----

function LatencyPage() {
  const { snap, state } = useDesk();
  const now = Math.max(0, ...snap.phones.map((p) => p.last_seen));
  return (
    <Page title="Delay for each phone" sub="What each phone reports once a second. The output figure is the browser's own guess.">
      <table className="tbl" aria-label="Phone stats">
        <thead><tr><th>Musician</th><th>Buffer</th><th>Dropouts</th><th>Lost</th><th>Round trip</th><th>Output (estimate)</th><th>Last seen</th></tr></thead>
        <tbody>
          {snap.phones.map((p) => (
            <tr key={p.musician_id}>
              <td>{state.musicians.find((m) => m.id === p.musician_id)?.name ?? p.musician_id}</td>
              <td className="numc">{p.buffer_ms.toFixed(0)} ms</td><td className={"numc" + (p.underruns > 0 ? " warnc" : "")}>{p.underruns}</td><td className={"numc" + (p.lost > 0 ? " warnc" : "")}>{p.lost}</td>
              <td className="numc">{p.rtt_ms.toFixed(0)} ms<span className={"lbar" + (p.rtt_ms >= 30 ? " slow" : "")} aria-hidden="true" style={{ "--w": Math.min(1, p.rtt_ms / 60) } as React.CSSProperties} /></td>
              <td className="numc">{p.output_latency_ms === null ? "-" : p.output_latency_ms.toFixed(0) + " ms"}</td>
              <td>{now - p.last_seen < 3000 ? "Now" : Math.round((now - p.last_seen) / 1000) + " s before the newest"}</td>
            </tr>
          ))}
          {snap.phones.length === 0 && <tr><td colSpan={7} className="empty">No phone is sending numbers yet. They appear a second after a musician taps Start listening.</td></tr>}
        </tbody>
      </table>
      <p className="note">These are the network's and the buffer's numbers. The whole delay, from the mixer to the ear, is not measured here.</p>
    </Page>
  );
}

// ---- Safety ----

function SafetyPage() {
  const { api, state } = useDesk();
  const cmd = useCmd();
  const s = state.safety.default;
  const faded = state.ears_faded;
  return (
    <Page title="Hearing safety" sub="These limits apply to new musicians. Each musician's own ceiling is on their Master strip in Mix.">
      <section className={"bigpanic" + (faded ? " faded" : "")} aria-label="Panic">
        <button className={"panic big" + (faded ? " faded" : "")} onClick={() => void cmd(() => (faded ? api.unfadeAllEars() : api.fadeAllEars()))}>
          <Icon n={faded ? "ear" : "quiet"} /><span><b>{faded ? "Bring ears back" : "Fade all ears"}</b></span></button>
        <div><h3>{faded ? "Every ear is silent now" : "The red button"}</h3>
          <p className="note">Every phone and wired monitor goes quiet over one second. Bringing them back starts low and rises gently. It is in the top bar on every page, and the Esc key does the same.</p></div>
      </section>
      <section aria-label="Ear limits" className="setl">
        <div className="setc"><div><h3>Ceiling</h3><p className="note">The loudest a phone mix can get. A limiter holds it.</p></div>
          <NumField label="Ceiling" bare unit="dB" value={s.ceiling_db} min={-12} max={0} step={0.5} onCommit={(v) => void cmd(() => api.setSafety({ ceilingDb: v }))} /></div>
        <div className="setc"><div><h3>Safe start</h3><p className="note">On join, reconnect and after a fade, sound starts this far below the musician's level.</p></div>
          <NumField label="Safe start" bare unit="dB" value={s.safe_start_db} min={-40} max={0} onCommit={(v) => void cmd(() => api.setSafety({ safeStartDb: v }))} /></div>
        <div className="setc"><div><h3>Fade-in</h3><p className="note">How long the rise from the safe start takes.</p></div>
          <NumField label="Fade-in" bare unit="ms" value={s.fade_in_ms} min={500} max={10000} step={100} onCommit={(v) => void cmd(() => api.setSafety({ fadeInMs: v }))} /></div>
      </section>
      <section aria-label="House and stage" className="setl">
        <div className="setc"><div><h3>Stage lock</h3><p className="note">While on, leaders' phones and MIDI pedals cannot play, stop or jump. This desk always can. Musicians still change their own mix.</p></div>
          <Toggle on={state.stage_locked} label={state.stage_locked ? "Stage is locked" : "Stage lock is off"} onChange={(on) => void cmd(() => api.setStageLock(on))} /></div>
        <div className="setc"><div><h3>House delay</h3><p className="note">Tracks to the house wait this long, so the room hears them with the band, who play to a click that arrives a little late on phones.</p></div>
          <NumField label="House delay" bare unit="ms" value={state.patch.house_delay_ms} min={0} max={100} onCommit={(v) => void cmd(() => api.setHouseDelay(v))} /></div>
      </section>
    </Page>
  );
}
