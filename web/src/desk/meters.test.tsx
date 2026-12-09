// @vitest-environment jsdom
// Meters arrive 15 times a second. A meters push moves the meter that shows it and leaves the rest of the desk
// alone: the meter subscribes to the meters store, the page subscribes to the snapshot only.
import { afterEach, describe, expect, it } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { App } from "./App";
import { createFakeDesk } from "./fake";
import { BackendCtx, meterPos, useDesk } from "./ui";

afterEach(cleanup);

describe("meters push", () => {
  it("moves the master meter and does not render a component that only reads the snapshot", () => {
    const fake = createFakeDesk();
    let renders = 0;
    function Plain() { useDesk(); renders++; return null; }
    render(
      <BackendCtx.Provider value={fake.backend}>
        <App backend={fake.backend} initialPage="mix" />
        <Plain />
      </BackendCtx.Provider>,
    );
    const fill = () => (document.querySelector(".pinned .mts .meter i") as HTMLElement).style.clipPath;
    // jsdom rewrites the four-value inset, so read the height the fill keeps: `inset(<cut>% ...)`
    const top = () => parseFloat(fill().slice("inset(".length));
    expect(top()).toBeCloseTo((1 - meterPos(-18)) * 100, 3);
    expect(renders).toBe(1);
    act(() => fake.emitMeters({ inputs: {}, groups: {}, mixes: { ana: [-3, -3] }, limiter_gr: { ana: 0 } }));
    expect(top()).toBeCloseTo((1 - meterPos(-3)) * 100, 3);
    expect(renders).toBe(1);
  });
});
