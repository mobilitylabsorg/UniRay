import { describe, expect, it } from "vitest";

import { pictureFor } from "./customMascot";

describe("pictureFor", () => {
  it("a state's own picture first, then any other", () => {
    expect(pictureFor({ offline: "a", connected: "b" }, "offline")).toBe("a");
    expect(pictureFor({ offline: "a", connected: "b" }, "connecting")).toBe("b");
    expect(pictureFor({ connecting: "c" }, "connected")).toBe("c");
    expect(pictureFor({}, "offline")).toBeUndefined();
  });
});
