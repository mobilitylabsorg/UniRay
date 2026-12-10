import { describe, expect, it } from "vitest";

import { planResize } from "./windowFit";

const narrow = { width: 420, height: 720 };

describe("planResize", () => {
  it("widens a narrow window for a page and remembers what it was", () => {
    const plan = planResize(false, narrow, null);
    expect(plan.size).toEqual({ width: 1040, height: 720 });
    expect(plan.grown?.from).toEqual(narrow);
  });

  it("leaves a wide window alone", () => {
    expect(planResize(false, { width: 1400, height: 900 }, null)).toEqual({ size: null, grown: null });
  });

  it("goes back on the way to the connection screen", () => {
    const grown = planResize(false, narrow, null).grown;
    expect(planResize(true, { width: 1040, height: 720 }, grown)).toEqual({ size: narrow, grown: null });
  });

  it("keeps the size the user gave the window meanwhile", () => {
    const grown = planResize(false, narrow, null).grown;
    expect(planResize(true, { width: 1300, height: 720 }, grown)).toEqual({ size: null, grown: null });
  });

  it("goes back when the widening has not landed yet", () => {
    const grown = planResize(false, narrow, null).grown;
    expect(planResize(true, narrow, grown)).toEqual({ size: narrow, grown: null });
  });

  it("keeps a taller window's height", () => {
    expect(planResize(false, { width: 420, height: 900 }, null).size).toEqual({ width: 1040, height: 900 });
  });
});
