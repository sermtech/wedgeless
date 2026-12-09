import { useEffect, useState } from "react";
import { Icon, SampleTag, Sheet, useSession, useView } from "./ui";
import { errorCode, errorText } from "./session";
import { LICENSE_NAME, SOURCE_URL } from "../core/source";

/** the found server plus the QR and typed-address fallbacks; also used by the server-lost sheet */
export function ServerPicker() {
  const s = useSession();
  const v = useView();
  const [mode, setMode] = useState<"none" | "qr" | "addr">("none");
  const [addr, setAddr] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const apply = async (text: string) => {
    setErr(null);
    try { await s.setServer(text); setMode("none"); } catch (e) { setErr(errorText(e)); }
  };
  const scan = async () => {
    setMode("qr");
    setErr(null);
    const Detector = (window as unknown as { BarcodeDetector?: new (o: { formats: string[] }) => { detect(v: HTMLVideoElement): Promise<{ rawValue: string }[]> } }).BarcodeDetector;
    if (!Detector || !navigator.mediaDevices?.getUserMedia) {
      setErr("This browser cannot read QR codes. Type the address instead.");
      return;
    }
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: "environment" } });
      const video = document.createElement("video");
      video.srcObject = stream;
      await video.play();
      const det = new Detector({ formats: ["qr_code"] });
      for (let i = 0; i < 200; i++) {
        const hit = (await det.detect(video))[0];
        if (hit) { stream.getTracks().forEach((t) => t.stop()); await apply(hit.rawValue); return; }
        await new Promise((r) => setTimeout(r, 300));
      }
      stream.getTracks().forEach((t) => t.stop());
      setErr("No QR code found. Type the address instead.");
    } catch (e) {
      setErr("The camera did not open. Type the address instead.");
    }
  };
  return (
    <div className="stack">
      <div className="card server">
        <div className="ic"><Icon n="wifi" /></div>
        <div><b>{v.serverName}</b><span className="s">{v.baseUrl}</span></div>
      </div>
      <div className="two tiles">
        <button className="btn alt" onClick={scan}><Icon n="qr" />Scan QR code</button>
        <button className="btn alt" onClick={() => setMode(mode === "addr" ? "none" : "addr")}><Icon n="kbd" />Type the address</button>
      </div>
      {mode === "addr" && (
        <form className="card" onSubmit={(e) => { e.preventDefault(); void apply(addr.trim()); }}>
          <label className="f" htmlFor="addr">Address on the engineer's screen</label>
          <input id="addr" className="txt" inputMode="url" autoCapitalize="off" autoCorrect="off" value={addr}
            onChange={(e) => setAddr(e.target.value)} placeholder="192.168.1.20:8843" />
          <button className="btn alt" type="submit">Use this address</button>
        </form>
      )}
      {mode === "qr" && <p className="sub">Point the camera at the code on the engineer's screen.</p>}
      {err && <p className="err" role="alert">{err}</p>}
    </div>
  );
}

const REFRESH_MS = 3000;

export function Join({ onStarted }: { onStarted: () => void }) {
  const s = useSession();
  const v = useView();
  const [pick, setPick] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [refused, setRefused] = useState(false);
  // the password was refused at least once on this visit: the help stays while the person types the next try
  const [wrongOnce, setWrongOnce] = useState(false);
  // the band password is asked once (first join) and again when the server refuses it; after that it is remembered
  const [askPassword, setAskPassword] = useState(() => !s.getBandPassword());
  const [password, setPassword] = useState(() => s.getBandPassword() ?? "");
  const chosen = v.musicians.find((m) => m.id === pick);
  // another phone is listening as this name: Start here would be refused (the server answers busy)
  const taken = !!chosen?.joined && chosen.id !== v.ownId;
  // a reloaded phone still holds its seat through the stored token: its name is picked and the password is not asked again
  useEffect(() => { if (v.ownId) setPick((p) => p ?? v.ownId); }, [v.ownId]);
  // the engineer may add the musician after this page opened: ask for the list again while it is empty
  const empty = v.musicians.length === 0;
  useEffect(() => {
    if (!empty) return;
    const t = setInterval(() => {
      s.refreshMusicians().catch((e: unknown) => {
        // a dropped or slow socket is shown by the connection sheet; anything else is a bug
        if (!(e instanceof Error && (e.name === "ConnectionLostError" || e.name === "RequestTimeoutError"))) throw e;
      });
    }, REFRESH_MS);
    return () => clearInterval(t);
  }, [empty, s]);
  const resumed = !!v.ownId && pick === v.ownId && !refused;
  // iOS creates the AudioContext inside the tap: unlock() runs first, before any await; then join, then start
  const start = async () => {
    if (!pick || busy || taken) return;
    s.player.unlock();
    if (askPassword && password.trim()) s.setBandPassword(password.trim());
    setBusy(true);
    setErr(null);
    try {
      await s.join(pick);
      await s.player.start();
      onStarted();
    } catch (e) {
      if (errorCode(e) === "password_wrong") { setAskPassword(true); setRefused(true); setWrongOnce(true); }
      setErr(errorText(e, "join"));
    } finally {
      setBusy(false);
    }
  };
  const list = v.musicians.length > 0;
  // one decision at a time: the name first, then the password it needs (asked beside the Start button)
  const needPassword = askPassword && !resumed && list && !!pick;
  return (
    <div className="screen on join">
      <div className="scroll">
        <div className="jhead">
          <div className="brand"><span className="mark"><Icon n="phones" /></span>Wedgeless</div>
          <span className="jsrv" title={v.baseUrl}><span className="cdot" /><span>{v.serverName}</span></span>
        </div>
        {v.released && <p className="warnnote" role="status">The engineer freed your name. Pick your name to start again.</p>}
        <h2 className="t">{list ? "Who are you?" : "Found your band's server"}</h2>
        {list ? (
          <p className="sub">{resumed && chosen ? "Welcome back, " + chosen.name + ". Tap Start listening to go on." : "Pick your name. The sound engineer made this list."}</p>
        ) : (
          <div className="jempty" role="status">
            <span className="jeico"><Icon n="me" /></span>
            <p><b>Waiting for your name</b></p>
            <p>The sound engineer has not added any musicians yet. Ask them to add your name on the desk.</p>
            <p className="jlook"><span className="jdot" />Looking again every few seconds</p>
          </div>
        )}
        <div className="names" role="radiogroup" aria-label="Your name">
          {v.musicians.map((m) => {
            const own = m.id === v.ownId;
            const busy = m.joined && !own;
            return (
              <button key={m.id} className={"name" + (busy ? " busy" : "")} role="radio" aria-checked={pick === m.id} onClick={() => setPick(m.id)}>
                <span className="av" style={{ background: "oklch(0.8 0.1 " + ([...m.id].reduce((a, c) => a + c.charCodeAt(0), 0) * 47) % 360 + ")" }}>{m.name.trim().slice(0, 1).toUpperCase() || "?"}</span>
                <span className="who2"><span className="n">{m.name}</span><span className="r">{m.role === "leader" ? "Leader" : "Musician"}</span></span>
                <span className={"st" + (busy ? "" : " free")}>{own ? "This phone" : busy ? "Listening on another phone" : "Free"}</span>
                <span className="tick" aria-hidden="true"><Icon n="check" /></span>
              </button>
            );
          })}
        </div>
        {taken && <p className="warnnote">{chosen.name} is listening on another phone. Ask the engineer to free it (Musicians, Release), or pick another name.</p>}
        {list && (
          <ul className="checks" aria-label="Before you start">
            <li><Icon n="phones" />Wired headphones plugged in. Bluetooth adds a delay.</li>
            <li><Icon n="sun" />Use Brave with background play on: the sound keeps going with the screen off. In other browsers, keep the screen on.</li>
            <li><Icon n="spk" />Sound starts quiet and rises on its own.</li>
          </ul>
        )}
        <SampleTag show={v.sample} />
        {/* the way to another band's server: opened for the person when the password was refused (a wrong band is one cause) */}
        <details className="srv" open={wrongOnce || undefined}>
          <summary><span>{wrongOnce ? "Wrong band? Connect to another server" : "Connected to " + v.serverName + ". Another server?"}</span><Icon n="chev" /></summary>
          <ServerPicker />
        </details>
        <p className="hint ctr">Free software ({LICENSE_NAME}). <a href={SOURCE_URL} target="_blank" rel="noopener noreferrer">Source code</a></p>
      </div>
      <div className="startbar">
        {needPassword && (
          <div className="pw">
            <label className="f" htmlFor="bandpw">Band password</label>
            <input id="bandpw" className="txt" autoCapitalize="off" autoCorrect="off" autoComplete="off" spellCheck={false} enterKeyHint="go" value={password} aria-invalid={refused || undefined}
              aria-describedby="bandpw-help" onChange={(e) => { setPassword(e.target.value); setRefused(false); }}
              onKeyDown={(e) => { if (e.key === "Enter") void start(); }} placeholder="Ask the engineer" />
            <p className="hint" id="bandpw-help">{wrongOnce ? "It is on the engineer's screen: the Musicians page, under the QR code." : "One word for the whole band. This phone remembers it."}</p>
          </div>
        )}
        <button className={"btn start" + (busy ? " busy" : "")} aria-disabled={!pick || busy || taken} onClick={start}>{busy ? <span className="spin" aria-hidden="true" /> : <Icon n="spk" />}{busy ? "Connecting..." : "Start listening"}</button>
        {!pick && !err && <p className="hint ctr">{list ? "Pick your name first." : "Your name is not on the list yet."}</p>}
        {taken && !err && <p className="hint ctr">{chosen.name} is listening on another phone.</p>}
        {err && <p className="err ctr" role="alert">{err}</p>}
      </div>
    </div>
  );
}

export function ServerLost({ onRetry, error }: { onRetry: () => void; error: string | null }) {
  return (
    <Sheet title="Lost the server">
      <p className="lead">This phone cannot reach the band's server. Your mix is saved.</p>
      <button className="btn" onClick={onRetry}>Try again</button>
      {error && <p className="err" role="alert">{error}</p>}
      <h3 className="sec">If it does not come back, check these</h3>
      <ul className="checklist">
        <li>This phone is on the stage Wi-Fi.</li>
        <li>The PC with Wedgeless is on.</li>
        <li>No VPN is running on this phone.</li>
        <li>On iPhone: Local Network is allowed for this browser.</li>
      </ul>
      <h3 className="sec">Another server?</h3>
      <ServerPicker />
    </Sheet>
  );
}
