import { useState } from "react";
import { Join, ServerLost } from "./Join";
import { Leader } from "./Leader";
import { MessagePop } from "./Messages";
import { MixScreen } from "./MixScreen";
import type { PhoneSession } from "./session";
import { SessionContext, Sheet, useNote, usePlayerState, useSession, useView } from "./ui";

function Running() {
  const s = useSession();
  const v = useView();
  const state = usePlayerState();
  const [tab, setTab] = useState<"mix" | "leader">("mix");
  const { note, run } = useNote();
  // unlock, join and start run inside the Try again tap
  const retry = () => { const id = v.musician?.id; if (id) { s.player.unlock(); run(s.join(id).then(() => s.player.start())); } };
  return (
    <div className="app">
      {v.isLeader && (
        <div className={"tabs" + (tab === "leader" ? " leader-tab" : "")} role="tablist">
          <button role="tab" aria-selected={tab === "mix"} onClick={() => setTab("mix")}>My mix</button>
          <button role="tab" aria-selected={tab === "leader"} onClick={() => setTab("leader")}>Leader</button>
        </div>
      )}
      {v.isLeader && tab === "leader" ? <Leader onMix={() => setTab("mix")} /> : <MixScreen />}
      <MessagePop />
      {state === "connecting" && <Sheet title="Connecting"><p className="lead busyline"><span className="spin" aria-hidden="true" />Joining the band's server. The sound starts quiet and rises on its own.</p></Sheet>}
      {state === "reconnecting" && (
        <Sheet title="Reconnecting">
          <p className="lead busyline"><span className="spin" aria-hidden="true" />The sound dropped. This phone is joining again on its own, and the sound fades back in.</p>
          <p>Your mix is saved. Nothing to do.</p>
        </Sheet>
      )}
      {state === "server_lost" && <ServerLost onRetry={retry} error={note} />}
    </div>
  );
}

export function App({ session }: { session: PhoneSession }) {
  return (
    <SessionContext.Provider value={session}>
      <Gate />
    </SessionContext.Provider>
  );
}

function Gate() {
  const [started, setStarted] = useState(false);
  const state = usePlayerState();
  return started && state !== "idle" ? <Running /> : <Join onStarted={() => setStarted(true)} />;
}
