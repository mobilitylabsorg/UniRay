import { describe, expect, it } from "vitest";

import { parseServerName, pickerLine } from "./serverName";

describe("pickerLine", () => {
  it("keeps the country flag in front of the name", () => {
    expect(pickerLine(parseServerName("🇩🇪 【⚗️】 Bokrug | Hysteria"))).toBe("🇩🇪 ⚗️ Bokrug · Hysteria");
  });

  it("shows the globe of a balancer and nothing for a name without a flag", () => {
    expect(pickerLine(parseServerName("🌐 Auto"))).toBe("🌐 Auto");
    expect(pickerLine(parseServerName("My server"))).toBe("My server");
  });
});
