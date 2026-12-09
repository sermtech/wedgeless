// Playback page, the show screen (PLAN-PLAYER section 6): under the transport and the timeline, the section launcher
// across the page (its first row holds the queue, which never changes its height, and what a press on a section does),
// then the tracks console beside the setlist with the pad under it. Every part scrolls inside itself.

import { useState } from "react";
import { QueueStrip } from "./QueueStrip";
import { SectionsPane } from "./SectionsPane";
import { SetlistPane } from "./SetlistPane";
import { PadPanel, TracksPane } from "./TracksPane";

export { STATE_WORDS } from "./SectionsPane";

export function PlaybackPage() {
  // on a tablet in portrait the tracks and the setlist share the room under the sections: one at a time
  const [tab, setTab] = useState<"tracks" | "setlist">("tracks");
  return (
    <section className="page wide pgfill" aria-label="Playback">
      <div className="panes" data-tab={tab}>
        <SectionsPane queue={<QueueStrip />} />
        <div className="ptabs" role="tablist" aria-label="Tracks or setlist">
          <button role="tab" aria-selected={tab === "tracks"} aria-controls="tracks-pane" onClick={() => setTab("tracks")}>Tracks</button>
          <button role="tab" aria-selected={tab === "setlist"} aria-controls="setlist-pane" onClick={() => setTab("setlist")}>Setlist</button>
        </div>
        <TracksPane />
        <div className="sidecol">
          <SetlistPane />
          <PadPanel />
        </div>
      </div>
    </section>
  );
}
