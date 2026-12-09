import { describe, expect, it } from "vitest";

import { mascotState, resolveMascot } from "./mascot";

describe("resolveMascot", () => {
  it("auto follows the theme: the cyber girl for anime, none otherwise", () => {
    expect(resolveMascot("auto", "anime")).toBe("cyber");
    expect(resolveMascot("auto", "classic")).toBe("none");
    expect(resolveMascot("auto", "gamer")).toBe("none");
    expect(resolveMascot(undefined, undefined)).toBe("none");
  });
  it("a choice wins in any theme", () => {
    expect(resolveMascot("chibi", "classic")).toBe("chibi");
    expect(resolveMascot("none", "anime")).toBe("none");
    expect(resolveMascot("cyber", "gamer")).toBe("cyber");
  });
});

describe("mascotState", () => {
  it("follows the connection", () => {
    expect(mascotState("disconnected", false)).toBe("offline");
    expect(mascotState("connecting", false)).toBe("connecting");
    expect(mascotState("disconnecting", false)).toBe("connecting");
    expect(mascotState("connected", false)).toBe("connected");
  });
  it("an error is offline", () => {
    expect(mascotState("connecting", true)).toBe("offline");
    expect(mascotState("connected", true)).toBe("offline");
  });
});
